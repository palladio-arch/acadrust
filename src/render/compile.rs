//! Walk a drawing into a [`Scene`](super::Scene).

use std::collections::{HashMap, HashSet};

use crate::document::CadDocument;
use crate::entities::{EntityType, Insert, LwPolyline, Text};
use crate::types::{Handle, Matrix3, Matrix4, Transform, Vector2, Vector3};

use super::attachment::{AttachmentLayers, AttachmentScope, Look};
use super::curves::{
    arc_curve, arc_points, boundary_curves, bulge_curve, circle_curve, circle_points, curve_ends,
    ellipse_curve, ellipse_points, extract_range, fan_triangles, map_curve, path_length,
    point_at_distance, point_chains, sample_curve, spline_curves, spline_points, transform_curve,
};
use super::dash::{fit_periodic, fit_runs, fitted_elements, fitted_work, polyline_length, runs_on_segments,
    visit_segment_pieces_at, Run, SegmentPiece, MAX_PATTERN_REPEATS};
use super::polygon_cut::{xy, Bounds, Cut, EdgeLines, PolygonCut};
use super::scene::{
    Curve, DrawPath, EntityRef, FallbackEntry, Scene, SkippedEntity, Stroke, StrokePattern,
};
use super::style::{pattern_elements, resolve_style, Frame, StyleCache};
use super::visual_style;
use super::xref::{BoundDrawings, BoundFailure, XrefLink};
use super::{
    ArrayCell, ClipBoundary, ClipSense, ClipSource, CompileLimit, CompileOptions, CompileTextError,
    CompiledSheet,
    Diagnostic, DiagnosticKind, DrawingId, InstanceKind, InstanceStep, Provenance, RecordId,
    OutlineFill, PicturePlacement, ResourceKind, SheetOptions, Showing, TextBackground,
    TextContentRef, TextItem, TextItemRef, TextMode, TextTransform, ViewportProjection, ViewportShowing,
};

type TextVisitor<'a> = dyn for<'item> Fn(TextItemRef<'item>, &Provenance) -> bool + 'a;

pub(crate) fn compile(doc: &CadDocument, options: &CompileOptions) -> Scene {
    compile_scene(doc, options, None, None)
        .expect("legacy compilation returns a scene")
        .expect("legacy compilation has no visitor")
        .scene
}

pub(crate) fn compile_with(
    doc: &CadDocument,
    options: &CompileOptions,
    sheet: &SheetOptions<'_>,
) -> Result<CompiledSheet, CompileLimit> {
    compile_scene(doc, options, Some(sheet), None)
        .map(|output| output.expect("compilation has no visitor"))
}

pub(crate) fn compile_with_text<E>(
    doc: &CadDocument,
    options: &CompileOptions,
    sheet: &SheetOptions<'_>,
    visit: impl for<'a> FnMut(TextItemRef<'a>, &Provenance) -> Result<(), E>,
) -> Result<CompiledSheet, CompileTextError<E>> {
    let visitor = std::cell::RefCell::new((visit, None));
    let dispatch = |item: TextItemRef<'_>, source: &Provenance| {
        let mut visitor = visitor.borrow_mut();
        match (visitor.0)(item, source) {
            Ok(()) => true,
            Err(error) => {
                visitor.1 = Some(error);
                false
            }
        }
    };
    match compile_scene(doc, options, Some(sheet), Some(&dispatch)) {
        Ok(Some(output)) => Ok(output),
        Ok(None) => Err(CompileTextError::Visitor(visitor.into_inner().1.expect("a halted visitor returned an error"))),
        Err(limit) => Err(CompileTextError::Limit(limit)),
    }
}

fn compile_scene<'a>(
    doc: &'a CadDocument,
    options: &'a CompileOptions,
    sheet_options: Option<&'a SheetOptions<'a>>,
    text_visitor: Option<&'a TextVisitor<'a>>,
) -> Result<Option<CompiledSheet>, CompileLimit> {
    let mut visual = visual_style::resolve(doc, &options.visual_style);
    if let Some(linetypes) = options.linetypes {
        visual.linetypes = linetypes;
    }
    let block = match &options.space {
        super::DisplaySpace::Model => Some("*Model_Space".to_string()),
        super::DisplaySpace::Layout(name) => super::sheet::layout_block_name(doc, name),
    };
    let Some(block) = block else {
        let mut scene = blank_scene(doc, options, visual, false);
        if let Some(sheet) = sheet_options {
            let mut output = CompiledSheet::new(scene);
            output.diagnostics.push(Diagnostic {
                source: Provenance {
                    showing: Showing::Paper,
                    instances: std::sync::Arc::from([]),
                    object: RecordId { drawing: sheet.root, handle: Handle::NULL },
                    record: None,
                },
                entity_kind: "Layout",
                kind: DiagnosticKind::NotShown,
            });
            return Ok(Some(output));
        }
        let name = match &options.space {
            super::DisplaySpace::Layout(name) => name.clone(),
            super::DisplaySpace::Model => "Model".to_string(),
        };
        scene.skipped.push(SkippedEntity {
            kind: "Layout".to_string(),
            reason: format!("layout {name} was not found"),
            source: EntityRef {
                handle: Handle::NULL,
                insert_path: std::sync::Arc::from([]),
            },
        });
        return Ok(Some(CompiledSheet::new(scene)));
    };
    let sheet = super::sheet::is_sheet_block(&block);
    let viewports_first = match &options.space {
        super::DisplaySpace::Layout(name) => sheet && super::sheet::draws_viewports_first(doc, name),
        super::DisplaySpace::Model => false,
    };
    let scene = blank_scene(doc, options, visual, sheet);
    let visual = scene.visual_style.clone();
    let xrefs = if sheet_options.is_none() {
        super::xref::load(doc, &options.xref_files)
    } else {
        Default::default()
    };
    let bound_drawings = BoundDrawings::default();
    let mut compiler = Compiler {
        doc,
        root_doc: doc,
        attachments: Vec::new(),
        attachment_layers: HashMap::new(),
        doc_id: DocId::Legacy(0),
        xrefs: &xrefs,
        bound_drawings: &bound_drawings,
        sheet_walk: sheet_options.map(SheetWalk::new),
        text_visitor,
        text_halted: false,
        other_docs: HashMap::new(),
        scene,
        visual,
        stack: HashSet::new(),
        font_dirs: if sheet_options.is_some() { &[] } else { &options.font_dirs },
        font_files: &options.font_files,
        resource_dirs: if sheet_options.is_some() { &[] } else { &options.resource_dirs },
        fonts: HashMap::new(),
        foreign_mark_fonts: HashMap::new(),
        mark_style_scope: None,
        #[cfg(feature = "render")]
        ttf_fonts: HashMap::new(),
        sheet,
        viewports_first,
        pattern_scale: 1.0,
        paper_pattern_scale: match &options.space {
            super::DisplaySpace::Layout(name) if sheet && options.skip_non_plot_layers => {
                super::sheet::layout_psltscale(doc, name)
                    .unwrap_or(doc.header.paper_space_linetype_scaling)
            }
            _ => doc.header.paper_space_linetype_scaling,
        },
        annotation: None,
        annotation_resolved: false,
        annotative_blocks: HashMap::new(),
        block_scale: 1.0,
        viewport_frozen: HashSet::new(),
        sort_tables: sort_tables_by_owner(doc),
        solid_style: options.solid_style,
        chord_tolerance: options.chord_tolerance,
        include_hidden_layers: options.include_hidden_layers,
        skip_non_plot_layers: options.skip_non_plot_layers,
        plot_weight_scale: options.skip_non_plot_layers.then(|| {
            super::sheet::plot_lineweight_scale(doc, &options.space, sheet_options.is_some())
        }),
        linetypes: options.linetypes,
        curve_samples: options.curve_samples,
        active_transform: Transform::identity(),
        budget: options.max_vertices.map(VertexBudget::new),
        max_hatch_pattern_lines: options.max_hatch_pattern_lines,
        model_bounds: Vec::new(),
        measuring: false,
        decorated_sources: Vec::new(),
        viewport_cull: None,
        active_window: None,
        number_size: 0.0,
        seam_ends: false,
        model_viewports: 0,
        current_viewport: None,
        template_viewports: if sheet { template_viewports(doc, &block) } else { HashSet::new() },
        styles: StyleCache::default(),
        linetype_mode: options.linetype_mode,
        patterns: PatternTable::default(),
        order: 0,
        cached_path: std::sync::Arc::from([]),
        stroke_cuts: Vec::new(),
        pending_strokes: Vec::new(),
        segment_stops: Vec::new(),
        block_depth: 0,
        depth_slab: None,
    };
    compiler.walk_block(&block, &Frame::model(), &Transform::identity(), &[]);
    if compiler.text_halted {
        return Ok(None);
    }
    let mut scene = compiler.scene;
    scene.patterns = compiler.patterns.elements;
    if let Some(state) = &mut compiler.sheet_walk {
        if let Some(budget) = &mut compiler.budget {
            if budget.spent(&scene, &state.fills) && state.limit.is_none() {
                state.limit = Some(CompileLimit::Vertices { limit: budget.max });
            }
        }
    }
    match compiler.sheet_walk {
        Some(state) => match state.limit {
            Some(limit) => Err(limit),
            None => Ok(Some(state.finish(scene))),
        },
        None => Ok(Some(CompiledSheet::new(scene))),
    }
}

/// Template viewports of the drawing views on sheet `block`. A drawing view
/// has a border (`ViewBorder`) and two viewports with its rectangle: the
/// active one, the real camera the border names, and a template looking at
/// the source model from above. AutoCAD draws the active one only.
fn template_viewports(doc: &CadDocument, block: &str) -> HashSet<Handle> {
    let entities: Vec<&EntityType> = doc.entities_in_block(block).collect();
    let borders: Vec<&crate::entities::ViewBorder> = entities
        .iter()
        .filter_map(|entity| match entity {
            EntityType::ViewBorder(border) => Some(border.as_ref()),
            _ => None,
        })
        .collect();
    if borders.is_empty() {
        return HashSet::new();
    }
    let close = |a: f64, b: f64| (a - b).abs() <= 1e-6 * (1.0 + a.abs().max(b.abs()));
    entities
        .iter()
        .filter_map(|entity| match entity {
            EntityType::Viewport(viewport) => Some(viewport),
            _ => None,
        })
        .filter(|viewport| {
            borders.iter().any(|border| {
                border.active_viewport != viewport.common.handle
                    && close(border.max[0] - border.min[0], viewport.width)
                    && close(border.max[1] - border.min[1], viewport.height)
                    && close((border.min[0] + border.max[0]) / 2.0, viewport.center.x)
                    && close((border.min[1] + border.max[1]) / 2.0, viewport.center.y)
            })
        })
        .map(|viewport| viewport.common.handle)
        .collect()
}

/// Cuts a ring at its proper self-crossings (two non-adjacent segments that
/// cross strictly inside both) into simple rings: a bow tie gives its two
/// triangles. Recursion is bounded; a pathological ring is kept as it is.
fn split_self_crossings(ring: &[Vector2], depth: usize) -> Vec<Vec<Vector2>> {
    let n = ring.len();
    if !(4..=4096).contains(&n) || depth > 32 {
        return vec![ring.to_vec()];
    }
    for i in 0..n {
        let (a, b) = (ring[i], ring[(i + 1) % n]);
        for j in i + 2..n {
            if i == 0 && j == n - 1 {
                continue;
            }
            let (c, d) = (ring[j], ring[(j + 1) % n]);
            if let Some(p) = proper_crossing(a, b, c, d) {
                // The crossing goes last: the nesting test samples the first
                // vertex, which must not lie on the other lobe.
                let mut first = ring[i + 1..=j].to_vec();
                first.push(p);
                let mut second = ring[j + 1..].to_vec();
                second.extend_from_slice(&ring[..=i]);
                second.push(p);
                let mut out = split_self_crossings(&first, depth + 1);
                out.extend(split_self_crossings(&second, depth + 1));
                return out;
            }
        }
    }
    vec![ring.to_vec()]
}

/// Crossing point strictly inside both segments `ab` and `cd`.
fn proper_crossing(a: Vector2, b: Vector2, c: Vector2, d: Vector2) -> Option<Vector2> {
    let (r, s) = (b - a, d - c);
    let denominator = r.x * s.y - r.y * s.x;
    if denominator.abs() < 1e-12 {
        return None;
    }
    let q = c - a;
    let t = (q.x * s.y - q.y * s.x) / denominator;
    let u = (q.x * r.y - q.y * r.x) / denominator;
    let eps = 1e-9;
    (t > eps && t < 1.0 - eps && u > eps && u < 1.0 - eps).then(|| a + r * t)
}

/// Translates every edge of a hatch boundary loop by `offset` (OCS).
fn translate_boundary(path: &mut crate::entities::BoundaryPath, offset: Vector2) {
    use crate::entities::BoundaryEdge;
    if offset.x == 0.0 && offset.y == 0.0 {
        return;
    }
    for edge in &mut path.edges {
        match edge {
            BoundaryEdge::Line(line) => {
                line.start = line.start + offset;
                line.end = line.end + offset;
            }
            BoundaryEdge::CircularArc(arc) => arc.center = arc.center + offset,
            BoundaryEdge::EllipticArc(arc) => arc.center = arc.center + offset,
            BoundaryEdge::Spline(spline) => {
                for point in &mut spline.control_points {
                    point.x += offset.x;
                    point.y += offset.y;
                }
                for point in &mut spline.fit_points {
                    *point = *point + offset;
                }
            }
            BoundaryEdge::Polyline(polyline) => {
                // `z` holds the bulge.
                for vertex in &mut polyline.vertices {
                    vertex.x += offset.x;
                    vertex.y += offset.y;
                }
            }
        }
    }
}

/// An external reference whose content is not in this drawing. A block that
/// still names an xref file (a bound or detached reference keeps its path)
/// but holds its own entities is ordinary content and is drawn.
pub(crate) fn is_unresolved_xref(record: &crate::tables::BlockRecord) -> bool {
    (record.is_external_reference() || !record.xref_path.is_empty())
        && record.entity_handles.is_empty()
}

fn blank_scene(
    doc: &CadDocument,
    options: &CompileOptions,
    visual: visual_style::ResolvedVisualStyle,
    sheet: bool,
) -> Scene {
    Scene {
        strokes: Vec::new(),
        fills: Vec::new(),
        glyphs: Vec::new(),
        pictures: Vec::new(),
        fallbacks: Vec::new(),
        skipped: Vec::new(),
        fonts: Vec::new(),
        missing_fonts: Vec::new(),
        dash_vertices: 0,
        patterns: Vec::new(),
        visual_style: visual,
        model_lineweight_px_per_mm: options.model_lineweight_px_per_mm,
        sheet_units_per_mm: if sheet {
            super::sheet::units_per_mm(doc.header.measurement)
        } else {
            0.0
        },
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum DocId {
    Legacy(usize),
    Bound(DrawingId),
}

struct SheetWalk<'a> {
    options: &'a SheetOptions<'a>,
    loaded: HashSet<DrawingId>,
    ancestors: Vec<DrawingId>,
    instances: std::sync::Arc<[InstanceStep]>,
    clips: std::sync::Arc<[ClipBoundary]>,
    owner: Option<RecordId>,
    generated: bool,
    sources: Vec<(u32, Provenance)>,
    diagnostics: Vec<Diagnostic>,
    viewports: Vec<ViewportShowing>,
    text: Vec<TextItem>,
    fills: Vec<OutlineFill>,
    pictures: Vec<PicturePlacement>,
    glyph_clips: HashMap<u32, std::sync::Arc<[ClipBoundary]>>,
    #[cfg(feature = "render")]
    raster_cache: super::raster_placement::RasterCache,
    limit: Option<CompileLimit>,
}

impl<'a> SheetWalk<'a> {
    fn new(options: &'a SheetOptions<'a>) -> Self {
        Self {
            options,
            loaded: HashSet::new(),
            ancestors: vec![options.root],
            instances: std::sync::Arc::from([]),
            clips: std::sync::Arc::from([]),
            owner: None,
            generated: false,
            sources: Vec::new(),
            diagnostics: Vec::new(),
            viewports: Vec::new(),
            text: Vec::new(),
            fills: Vec::new(),
            pictures: Vec::new(),
            glyph_clips: HashMap::new(),
            #[cfg(feature = "render")]
            raster_cache: Default::default(),
            limit: None,
        }
    }

    fn finish(mut self, scene: Scene) -> CompiledSheet {
        self.sources.sort_unstable_by_key(|(order, _)| *order);
        let mut result = CompiledSheet::new(scene);
        result.diagnostics = self.diagnostics;
        result.viewports = self.viewports;
        result.sources = self.sources;
        result.text = self.text;
        result.fills = self.fills;
        result.pictures = self.pictures;
        if !self.glyph_clips.is_empty() {
            result.glyph_clips = result.scene.glyphs.iter().map(|glyph| {
                self.glyph_clips.get(&glyph.order).cloned().unwrap_or_default()
            }).collect();
        }
        result
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LayerOmission {
    Off,
    Frozen,
    NoPlot,
    Defpoints,
    ViewportFrozen,
}

impl LayerOmission {
    fn report(self) -> (&'static str, DiagnosticKind) {
        match self {
            Self::Off => ("is off or frozen", DiagnosticKind::LayerOff),
            Self::Frozen => ("is off or frozen", DiagnosticKind::LayerFrozen),
            Self::ViewportFrozen => ("is frozen in this viewport", DiagnosticKind::ViewportLayerFrozen),
            Self::NoPlot | Self::Defpoints => ("is not plotted", DiagnosticKind::LayerNotPlotted),
        }
    }
}

struct Compiler<'a> {
    /// Drawing being walked: the host, or a loaded xref while its insert is drawn.
    doc: &'a CadDocument,
    root_doc: &'a CadDocument,
    attachments: Vec<AttachmentScope<'a>>,
    attachment_layers: HashMap<RecordId, std::sync::Arc<AttachmentLayers>>,
    doc_id: DocId,
    /// Drawings of [`CompileOptions::xref_files`](super::CompileOptions::xref_files).
    xrefs: &'a super::xref::XrefSet,
    bound_drawings: &'a BoundDrawings<'a>,
    sheet_walk: Option<SheetWalk<'a>>,
    text_visitor: Option<&'a TextVisitor<'a>>,
    text_halted: bool,
    /// Per-drawing caches of the drawings not being walked, by id.
    other_docs: HashMap<DocId, DocCaches<'a>>,
    /// Draw order tables by the block that owns them, for blocks without an
    /// extension dictionary: asked for every insert.
    sort_tables: HashMap<Handle, &'a crate::objects::SortEntitiesTable>,
    scene: Scene,
    /// Current visual style. Mirrors `scene.visual_style` so emitters can read
    /// it without cloning the resolved style for every primitive.
    visual: visual_style::ResolvedVisualStyle,
    stack: HashSet<String>,
    font_dirs: &'a [std::path::PathBuf],
    font_files: &'a [(String, Vec<u8>)],
    resource_dirs: &'a [std::path::PathBuf],
    fonts: HashMap<String, Option<FaceFont>>,
    /// A mark can use a style owned by a different drawing than its entity.
    foreign_mark_fonts: HashMap<*const CadDocument, HashMap<String, Option<FaceFont>>>,
    mark_style_scope: Option<super::attachment::LinetypeScope>,
    /// Parsed TrueType fonts, keyed by path. MText layout asks for advances
    /// repeatedly, so parsing the file per call would dominate compile time.
    #[cfg(feature = "render")]
    ttf_fonts: HashMap<std::path::PathBuf, Option<fontdue::Font>>,
    /// Layout tab. Lineweights are paper millimetres, and viewports open model space.
    /// The layout plots its viewports before its own objects.
    viewports_first: bool,
    sheet: bool,
    /// Extra multiplier for linetype lengths. Viewport contents use the
    /// viewport scale when `PSLTSCALE` is off, because the picture is already
    /// in paper units.
    pattern_scale: f64,
    paper_pattern_scale: bool,
    /// Annotation scale of the viewport being drawn.
    annotation: Option<super::annotation::AnnotationView>,
    annotation_resolved: bool,
    /// Whether a block holds an annotative object, at any depth, by upper-case name.
    annotative_blocks: HashMap<String, bool>,
    /// Scale of the inserts around the entity being drawn, for its linetype:
    /// a block's linetype is generated in block space, so its dashes, gaps
    /// and mark offsets grow with the insert like the marks themselves (which
    /// are drawn through [`Self::active_transform`]). See [`insert_block_scale`].
    block_scale: f64,
    viewport_frozen: HashSet<Handle>,
    solid_style: super::SolidStyle,
    /// ACIS chord tolerance from [`CompileOptions::chord_tolerance`](super::CompileOptions::chord_tolerance).
    chord_tolerance: Option<f64>,
    /// From [`CompileOptions::include_hidden_layers`](super::CompileOptions::include_hidden_layers).
    include_hidden_layers: bool,
    /// From [`CompileOptions::skip_non_plot_layers`](super::CompileOptions::skip_non_plot_layers).
    skip_non_plot_layers: bool,
    /// `None` for display, zero for a plot without assigned lineweights.
    plot_weight_scale: Option<f64>,
    /// Transform of the entity currently being emitted. This lets helpers
    /// that receive already-world-space points still inherit insert scale.
    active_transform: Transform,
    /// From [`CompileOptions::max_vertices`](super::CompileOptions::max_vertices).
    budget: Option<VertexBudget>,
    /// From [`CompileOptions::max_hatch_pattern_lines`](super::CompileOptions::max_hatch_pattern_lines).
    max_hatch_pattern_lines: Option<usize>,
    /// Model-space extents measured from what each top-level model entity
    /// draws, once per visual style a sheet's viewports use (a style decides
    /// what an entity draws: a face can be one edge in wireframe and a whole
    /// fill when shaded). See [`ModelBounds`].
    model_bounds: Vec<MeasuredBounds>,
    /// Set while [`Self::measure_model_bounds`] draws into its scratch scene.
    measuring: bool,
    /// Sources that drew, while measuring, a curve with the text or shapes of
    /// a complex linetype, with how far those reach from the curve (see
    /// [`Self::decoration_reach`]).
    decorated_sources: Vec<(EntityRef, f64)>,
    /// Viewport being drawn. Top-level model entities whose extents land
    /// outside its clip boundary are not drawn at all, instead of drawn then
    /// clipped.
    viewport_cull: Option<ViewportCull>,
    active_window: Option<Bounds>,
    /// The largest number that the places being drawn were worked out from
    /// on the way in through viewports and inserts, in units of the scene.
    number_size: f64,
    /// Whether the path being drawn has two ends where it closes.
    seam_ends: bool,
    /// Model viewports drawn so far. The first one walks model space whole:
    /// measuring costs one walk, which only pays off from the second viewport.
    model_viewports: usize,
    /// [`CompileOptions::linetypes`](super::CompileOptions::linetypes).
    linetypes: Option<bool>,
    /// [`CompileOptions::curve_samples`](super::CompileOptions::curve_samples).
    curve_samples: bool,
    /// Handle of the viewport whose model view is being drawn.
    current_viewport: Option<Handle>,
    /// Template viewports of the drawing views of the sheet: drawn by
    /// AutoCAD only through the active viewport their border names.
    template_viewports: HashSet<Handle>,
    /// Resolved styles shared by the primitives that use them.
    styles: StyleCache,
    /// [`CompileOptions::linetype_mode`](super::CompileOptions::linetype_mode).
    linetype_mode: super::LinetypeMode,
    /// Patterns of the strokes kept whole, moved to [`Scene::patterns`] at the
    /// end. Held here rather than in the scene, so the scratch scene of
    /// [`Self::measure_model_bounds`] cannot shift the indices.
    patterns: PatternTable,
    /// Rank of the entity being drawn, see [`Stroke::order`]. Raised by one each
    /// time [`Self::draw`] starts an entity, and not while measuring (the
    /// scratch scene is thrown away, and ranks must not depend on how many
    /// viewports measured).
    order: u32,
    /// Keep one copy of the current legacy handle chain for adjacent entities.
    cached_path: std::sync::Arc<[Handle]>,
    /// Record-bound strokes are cut before they enter the retained picture.
    stroke_cuts: Vec<StrokeCut>,
    pending_strokes: Vec<Stroke>,
    segment_stops: Vec<f64>,
    block_depth: usize,
    depth_slab: Option<DepthSlab>,
}

/// [`Scene::patterns`] being built, each element list stored once.
#[derive(Default)]
struct PatternTable {
    elements: Vec<Vec<f64>>,
    index: HashMap<Vec<u64>, u32>,
}

struct StrokePaint {
    style: std::sync::Arc<super::scene::Style>,
    marks: Vec<super::style::PatternMark>,
    lengths: Vec<f64>,
}

/// A TEXT justified to its middle or bottom also saves where its baseline
/// starts (the insertion point), as worked out from the font's own middle and
/// descenders. Stand it there instead of measuring again, when what is saved
/// can be a baseline: near the alignment point and not on it.
fn use_saved_baseline(label: &mut super::text_draw::GlyphLabel<'_>) {
    const MIDDLE: u8 = 4;
    if matches!(label.horizontal, 3 | 5) {
        label.vertical = 0;
        return;
    }
    if !label.use_alignment
        || (label.vertical == 0 && label.horizontal != MIDDLE)
        || label.backward
        || label.upside_down
    {
        return;
    }
    let up = Matrix3::rotation_z(label.rotation) * Vector3::UNIT_Y;
    let saved = label.insertion - label.alignment;
    let rise = saved.dot(&up);
    if saved.length() < 1e-9 || rise.abs() > 1.5 * label.height.abs() {
        return;
    }
    label.alignment = label.alignment + up * rise;
    label.vertical = 0;
    if label.horizontal == MIDDLE {
        label.horizontal = 1;
    }
}

impl PatternTable {
    fn intern(&mut self, elements: &[f64]) -> u32 {
        let key: Vec<u64> = elements.iter().map(|element| element.to_bits()).collect();
        let next = self.elements.len() as u32;
        let index = *self.index.entry(key).or_insert(next);
        if index == next {
            self.elements.push(elements.to_vec());
        }
        index
    }
}

/// Running vertex count against [`CompileOptions::max_vertices`](super::CompileOptions::max_vertices).
///
/// Counts are taken incrementally from where the previous check stopped, so
/// checking before every entity stays linear. A viewport's picture is counted
/// as it is drawn, then recounted once clipped to its window (see
/// `draw_viewport`), so a sheet is charged for what it keeps.
#[derive(Clone)]
struct VertexBudget {
    max: usize,
    counted: usize,
    strokes: usize,
    fills: usize,
    outlines: usize,
    pictures: usize,
    exceeded: bool,
}

impl VertexBudget {
    fn new(max: usize) -> Self {
        Self {
            max,
            counted: 0,
            strokes: 0,
            fills: 0,
            outlines: 0,
            pictures: 0,
            exceeded: false,
        }
    }

    /// `true` once `scene` holds more than `max` vertices.
    fn spent(&mut self, scene: &Scene, outlines: &[OutlineFill]) -> bool {
        if self.exceeded {
            return true;
        }
        self.strokes = self.strokes.min(scene.strokes.len());
        self.fills = self.fills.min(scene.fills.len());
        self.outlines = self.outlines.min(outlines.len());
        self.pictures = self.pictures.min(scene.pictures.len());
        self.counted += scene.strokes[self.strokes..]
            .iter()
            .map(|stroke| stroke.points.len())
            .sum::<usize>()
            + scene.fills[self.fills..]
                .iter()
                .map(|fill| fill.triangles.len())
                .sum::<usize>()
            + outlines[self.outlines..].iter().flat_map(|fill| &fill.rings).map(Vec::len).sum::<usize>()
            + scene.pictures[self.pictures..]
                .iter()
                .map(|picture| picture.triangles.len())
                .sum::<usize>();
        self.strokes = scene.strokes.len();
        self.fills = scene.fills.len();
        self.outlines = outlines.len();
        self.pictures = scene.pictures.len();
        self.exceeded = self.counted > self.max;
        self.exceeded
    }
}

/// A viewport's model-to-paper map and the paper box of its clip boundary.
struct ViewportCull {
    /// Index in [`Compiler::model_bounds`] of the extents to test against.
    bounds: usize,
    to_paper: Transform,
    /// Images of the model axes under the linear part of `to_paper`.
    axes: [Vector3; 3],
    low: Vector2,
    high: Vector2,
}

/// Extents of top-level model entities: `(h, h)` for the top-level entity
/// `h`, and `(insert, child)` for each entity of a top-level insert's block
/// (all array cells together; the attributes of a nested insert count with
/// that insert). Entities that draw nothing are absent; an entity that may
/// draw outside any box it measures has [`UNBOUNDED`] and is never culled.
type ModelBounds = HashMap<(Handle, Handle), (Vector3, Vector3)>;

/// Extents measured under one visual style.
struct MeasuredBounds {
    visual: visual_style::ResolvedVisualStyle,
    /// Linetype pattern scale while measuring. The text and shapes of a
    /// complex linetype grow with it.
    pattern_scale: f64,
    boxes: ModelBounds,
    /// For keys whose entities draw complex linetype text or shapes: how far
    /// those reach beyond the curve, measured under `pattern_scale` with no
    /// viewport transform.
    reach: HashMap<(Handle, Handle), f64>,
}

/// Box of an entity that must not be culled: its centre is not finite, which
/// the culling test reads as "may be visible".
const UNBOUNDED: (Vector3, Vector3) = (
    Vector3 {
        x: f64::NEG_INFINITY,
        y: f64::NEG_INFINITY,
        z: f64::NEG_INFINITY,
    },
    Vector3 {
        x: f64::INFINITY,
        y: f64::INFINITY,
        z: f64::INFINITY,
    },
);

/// A resolved TrueType font. `path` is empty when the bytes came from
/// `CompileOptions::font_files`; `name` is the lower-case file name.
#[derive(Clone)]
struct TtfRef {
    name: String,
    path: std::path::PathBuf,
}

#[cfg(feature = "render")]
impl TtfRef {
    fn cache_key(&self) -> std::path::PathBuf {
        if self.path.as_os_str().is_empty() {
            std::path::PathBuf::from(format!("memory:{}", self.name))
        } else {
            self.path.clone()
        }
    }
}

/// What the compiler keeps per drawing, swapped out while another drawing
/// (a loaded xref) is walked.
#[derive(Default)]
struct DocCaches<'a> {
    /// `None` until the drawing is first walked.
    sort_tables: Option<HashMap<Handle, &'a crate::objects::SortEntitiesTable>>,
    /// Keyed by text style name, which only means something in its drawing.
    fonts: HashMap<String, Option<FaceFont>>,
    /// Block names, of this drawing, being drawn.
    stack: HashSet<String>,
}

enum FaceFont {
    Shape { font: super::shx::ShapeFont, substituted: bool },
    TrueType(TtfRef),
}

enum PreparedLabel {
    Strokes(Vec<Vec<Vector3>>),
    TrueType(TtfRef),
}

fn is_ttf_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".ttf", ".ttc", ".otf"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

fn lower_file_name(name: &str) -> String {
    std::path::Path::new(name)
        .file_name()
        .map(|file| file.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| name.to_ascii_lowercase())
}

impl<'a> Compiler<'a> {
    /// Walk drawing `id` of `xrefs` from now on, until [`Self::leave_doc`]
    /// gets back the caches this returns.
    fn enter_doc(&mut self, id: DocId, doc: &'a CadDocument) -> (&'a CadDocument, DocId, DocCaches<'a>) {
        let caches = self.other_docs.remove(&id).unwrap_or_default();
        let sort_tables = caches.sort_tables.unwrap_or_else(|| sort_tables_by_owner(doc));
        let saved = DocCaches {
            sort_tables: Some(std::mem::replace(&mut self.sort_tables, sort_tables)),
            fonts: std::mem::replace(&mut self.fonts, caches.fonts),
            stack: std::mem::replace(&mut self.stack, caches.stack),
        };
        let previous = (std::mem::replace(&mut self.doc, doc), std::mem::replace(&mut self.doc_id, id));
        (previous.0, previous.1, saved)
    }

    fn leave_doc(&mut self, (doc, id, saved): (&'a CadDocument, DocId, DocCaches<'a>)) {
        let caches = DocCaches {
            sort_tables: Some(std::mem::replace(&mut self.sort_tables, saved.sort_tables.unwrap_or_default())),
            fonts: std::mem::replace(&mut self.fonts, saved.fonts),
            stack: std::mem::replace(&mut self.stack, saved.stack),
        };
        self.other_docs.insert(self.doc_id, caches);
        self.doc = doc;
        self.doc_id = id;
    }

    /// The nested inserts of the block of `entity`, a top-level insert, that
    /// own each attribute handle, and those whose attributes cannot be told
    /// apart (see [`attribute_owners`]). The block of a loaded xref is the
    /// model space of its drawing.
    fn attribute_owners(&self, entity: &EntityType) -> (HashMap<Handle, Handle>, Vec<Handle>) {
        let EntityType::Insert(insert) = entity else {
            return (HashMap::new(), Vec::new());
        };
        let Some(record) = self.doc.block_records.get(&insert.block_name) else {
            return (HashMap::new(), Vec::new());
        };
        if let DocId::Legacy(parent) = self.doc_id {
            if is_unresolved_xref(record) {
                if let Some(XrefLink::Loaded(id)) = self.xrefs.link(parent, &insert.block_name) {
                    let doc = self.xrefs.doc(*id);
                    if let Some(model) = doc.block_records.get("*Model_Space") {
                        return attribute_owners(doc, model);
                    }
                }
            }
        }
        attribute_owners(self.doc, record)
    }
}

impl<'doc> Compiler<'doc> {
    fn look(&self) -> Look<'_> {
        Look {
            root: if self.sheet_walk.is_some() { self.root_doc } else { self.doc },
            display: self.root_doc,
            scopes: &self.attachments,
            legacy: match self.doc_id {
                DocId::Legacy(id) if self.sheet_walk.is_none() => Some((self.xrefs, id)),
                _ => None,
            },
        }
    }

    fn style_owner(&self) -> &'doc CadDocument {
        use super::attachment::LinetypeScope;
        match self.mark_style_scope {
            None => self.doc,
            Some(LinetypeScope::Host) => self.root_doc,
            Some(LinetypeScope::Attachment(index)) => self.attachments[index - 1].doc,
            Some(LinetypeScope::Legacy(id)) => self.xrefs.doc(id),
        }
    }

    fn layer<'a, 's>(&'s self, common: &'a crate::entities::EntityCommon, frame: &'a Frame)
        -> (&'a str, Option<&'s crate::tables::Layer>)
    {
        let look = self.look();
        let (scope, name) = frame.layer_of(look.scope(), &common.layer);
        (name, look.layer(scope, name))
    }

    fn record_id(&self, handle: Handle) -> RecordId {
        let drawing = match self.doc_id {
            DocId::Bound(drawing) => drawing,
            DocId::Legacy(_) => self.sheet_walk.as_ref().map_or(DrawingId(0), |s| s.options.root),
        };
        RecordId { drawing, handle }
    }

    fn provenance(&self, handle: Handle) -> Option<Provenance> {
        let state = self.sheet_walk.as_ref()?;
        let record = self.record_id(handle);
        let showing = match self.current_viewport {
            Some(handle) => Showing::Viewport(RecordId { drawing: state.options.root, handle }),
            None if self.sheet => Showing::Paper,
            None => Showing::Model,
        };
        Some(Provenance {
            showing,
            instances: std::sync::Arc::clone(&state.instances),
            object: state.owner.unwrap_or(record),
            record: (!handle.is_null() && !state.generated).then_some(record),
        })
    }

    fn replace_owner(&mut self, owner: Option<RecordId>) -> Option<RecordId> {
        let state = self.sheet_walk.as_mut()?;
        std::mem::replace(&mut state.owner, owner)
    }

    fn diagnostic(&mut self, handle: Handle, entity_kind: &'static str, kind: DiagnosticKind) {
        let Some(state) = &self.sheet_walk else { return; };
        if self.measuring || (!state.options.list_hidden && matches!(kind,
            DiagnosticKind::LayerOff | DiagnosticKind::LayerFrozen |
            DiagnosticKind::LayerNotPlotted | DiagnosticKind::ViewportLayerFrozen
        )) {
            return;
        }
        if let Some(source) = self.provenance(handle) {
            if let Some(state) = &mut self.sheet_walk {
                state.diagnostics.push(Diagnostic { source, entity_kind, kind });
            }
        }
    }

    fn source_at(&mut self, handle: Handle, path: &[Handle]) -> EntityRef {
        if path != &*self.cached_path {
            self.cached_path = path.into();
        }
        EntityRef { handle, insert_path: std::sync::Arc::clone(&self.cached_path) }
    }

    fn omit_at(
        &mut self,
        entity: &EntityType,
        path: &[Handle],
        kind: DiagnosticKind,
        reason: impl FnOnce() -> String,
    ) {
        let handle = entity.common().handle;
        if self.sheet_walk.is_some() {
            self.diagnostic(handle, kind_of(entity), kind);
        } else {
            let source = self.source_at(handle, path);
            self.omit(source, kind_of(entity), kind, reason);
        }
    }

    fn omit(
        &mut self,
        source: EntityRef,
        entity_kind: &'static str,
        kind: DiagnosticKind,
        reason: impl FnOnce() -> String,
    ) {
        if self.sheet_walk.is_some() {
            self.diagnostic(source.handle, entity_kind, kind);
        } else {
            self.scene.skipped.push(SkippedEntity { kind: entity_kind.to_owned(), reason: reason(), source });
        }
    }

    fn substitution(&mut self, source: EntityRef, entity_kind: &'static str, kind: DiagnosticKind) {
        if self.sheet_walk.is_some() {
            self.diagnostic(source.handle, entity_kind, kind);
        } else {
            self.scene.fallbacks.push(FallbackEntry { kind: entity_kind.to_owned(), source });
        }
    }

    fn push_instance(&mut self, step: InstanceStep) -> Option<std::sync::Arc<[InstanceStep]>> {
        let state = self.sheet_walk.as_mut()?;
        if self.measuring {
            return None;
        }
        let instances = state.instances.iter().copied().chain([step]).collect();
        Some(std::mem::replace(&mut state.instances, instances))
    }

    fn restore_instances(&mut self, previous: Option<std::sync::Arc<[InstanceStep]>>) {
        if let (Some(previous), Some(state)) = (previous, &mut self.sheet_walk) {
            state.instances = previous;
        }
    }

    fn defer_text(&self) -> bool {
        !self.measuring && (self.text_visitor.is_some()
            || self.sheet_walk.as_ref().is_some_and(|state| state.options.text == TextMode::Defer))
    }

    fn push_text(
        &mut self,
        entity: &EntityType,
        frame: &Frame,
        style_name: &str,
        content: TextContentRef<'_>,
        transform: TextTransform,
        stored: bool,
    ) {
        if self.text_halted {
            return;
        }
        if let Some(slab) = self.depth_slab {
            let vertical = super::style::text_style(self.style_owner(), style_name).is_some_and(|style| style.is_vertical);
            let reach = content.reach(vertical);
            match slab.text_plane(transform.origin, [transform.axis_x, transform.axis_y], reach) {
                Cut::Keep => {}
                Cut::Drop => return,
                Cut::Crosses => self.diagnostic(entity.common().handle, kind_of(entity), DiagnosticKind::ClipStandIn),
            }
        }
        let Some(mut provenance) = self.provenance(entity.common().handle) else { return; };
        if !stored {
            provenance.record = None;
        }
        let font = super::deferred_text::requested_font(style_name, super::style::text_style(self.style_owner(), style_name));
        let style = resolve_style(self.look(), entity.common(), frame, &self.visual, self.sheet, self.plot_weight_scale);
        let style = self.styles.share(style);
        let state = self.sheet_walk.as_mut().expect("deferred text has sheet state");
        self.order += 1;
        let order = self.order;
        let item = TextItemRef {
            order,
            record: provenance.record,
            content,
            transform,
            font,
            style: &style,
            clips: &state.clips,
        };
        if let Some(visit) = self.text_visitor {
            self.text_halted = !visit(item, &provenance);
        } else {
            state.text.push(item.to_owned());
            state.sources.push((order, provenance));
        }
    }

    fn defer_tolerance(
        &mut self,
        tolerance: &crate::entities::Tolerance,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
    ) {
        if tolerance.text.trim().is_empty() {
            self.diagnostic(entity.common().handle, "Tolerance", DiagnosticKind::Empty);
            return;
        }
        let style = self.doc.dim_styles.get(&tolerance.dimension_style_name);
        let overridden = style.and_then(|style| style.with_overrides(&tolerance.common.extended_data));
        let style = overridden.as_ref().or(style);
        let height = if tolerance.text_height > 0.0 {
            tolerance.text_height
        } else {
            style.map_or(0.18, |style| style.dimtxt * style.dimscale)
        };
        let name = style.map_or("Standard", |style| style.dimtxsty.as_str());
        let normal = tolerance.normal.normalize();
        let axis_x = (tolerance.direction - normal * normal.dot(&tolerance.direction)).normalize();
        let axis_y = normal.cross(&axis_x);
        self.push_text(
            entity,
            frame,
            name,
            TextContentRef::SingleLine(super::SingleLineTextRef {
                value: &tolerance.text,
                height,
                width_factor: 1.0,
                oblique: 0.0,
                horizontal: crate::entities::TextHorizontalAlignment::Left,
                vertical: crate::entities::TextVerticalAlignment::Baseline,
                alignment_point: Vector3::ZERO,
                backward: false,
                upside_down: false,
            }),
            TextTransform {
                origin: transform.apply(tolerance.insertion_point),
                axis_x: transform.apply_rotation(axis_x),
                axis_y: transform.apply_rotation(axis_y),
                axis_z: transform.apply_rotation(normal),
            },
            false,
        );
    }

    fn push_paragraph(
        &mut self,
        mtext: &crate::entities::MText,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
    ) {
        if mtext_is_blank(mtext) {
            self.diagnostic(entity.common().handle, kind_of(entity), DiagnosticKind::Empty);
            return;
        }
        let (x, y) = mtext_text_axes(mtext);
        let flags = mtext.background_fill_flags;
        let mut style = resolve_style(self.look(), &mtext.common, frame, &self.visual, self.sheet, self.plot_weight_scale);
        let background = if flags & (1 | 16) == 0 {
            None
        } else {
            (style.aci, style.rgb) = match mtext.background_color {
                crate::types::Color::Rgb { r, g, b } => (None, [r, g, b]),
                crate::types::Color::Index(i) => (Some(i), crate::types::aci_table::aci_to_rgb(i).map_or(style.rgb, Into::into)),
                _ => (style.aci, style.rgb),
            };
            Some(TextBackground {
                use_sheet_background: flags & 2 != 0,
                aci: style.aci,
                rgb: style.rgb,
                opacity: style.opacity,
                scale: mtext.background_scale,
                frame: flags & 16 != 0,
            })
        };
        self.push_text(
            entity, frame, &mtext.style,
            TextContentRef::Paragraph(super::deferred_text::paragraph(mtext, background)),
            TextTransform {
                origin: transform.apply(mtext.insertion_point),
                axis_x: transform.apply_rotation(x),
                axis_y: transform.apply_rotation(y),
                axis_z: transform.apply_rotation(x.cross(&y)),
            },
            matches!(entity, EntityType::MText(_) | EntityType::AttributeEntity(_)),
        );
    }

    fn push_clip(&mut self, boundary: ClipBoundary) -> Option<std::sync::Arc<[ClipBoundary]>> {
        let state = self.sheet_walk.as_mut()?;
        let clips = state.clips.iter().cloned().chain([boundary]).collect();
        Some(std::mem::replace(&mut state.clips, clips))
    }

    fn restore_clips(&mut self, previous: Option<std::sync::Arc<[ClipBoundary]>>) {
        if let (Some(previous), Some(state)) = (previous, &mut self.sheet_walk) {
            state.clips = previous;
        }
    }

    fn walk_block(
        &mut self,
        name: &str,
        frame: &Frame,
        transform: &Transform,
        path: &[Handle],
    ) {
        let Some(record) = self.doc.block_records.get(name) else {
            return;
        };
        if is_unresolved_xref(record) {
            return;
        }
        let key = name.to_ascii_lowercase();
        if !self.stack.insert(key.clone()) {
            return;
        }
        let mut handles = self.ordered_handles(record);
        if (self.viewports_first || self.skip_non_plot_layers) && path.is_empty() && key != "*model_space" {
            // The plot puts one group wholly above the other. Preserve
            // painter order within each group, independent of the sheet flag.
            handles.sort_by_key(|h| {
                matches!(self.doc.get_entity(*h), Some(EntityType::Viewport(_))) != self.viewports_first
            });
        }
        let cull = path.is_empty() && key == "*model_space";
        let top_model = path.is_empty() && key == "*model_space";
        for handle in handles {
            if self.text_halted {
                break;
            }
            if cull && self.outside_viewport(handle) && !(self.annotation.is_some() && self.holds_annotative(handle)) {
                continue;
            }
            let Some(entity) = self.doc.get_entity(handle) else {
                continue;
            };
            if top_model && !self.shows_drawing_view(entity) {
                continue;
            }
            self.draw(entity, frame, transform, path);
        }
        self.stack.remove(&key);
    }

    /// `true` once the vertex budget is spent. The first time, records one
    /// [`VERTEX_BUDGET_EXCEEDED`](super::VERTEX_BUDGET_EXCEEDED) entry for
    /// `entity`.
    fn budget_spent(&mut self, entity: &EntityType, source: &EntityRef) -> bool {
        let Some(budget) = self.budget.as_mut() else {
            return false;
        };
        let reported = budget.exceeded;
        let outlines = self.sheet_walk.as_ref().map_or(&[][..], |state| state.fills.as_slice());
        if !budget.spent(&self.scene, outlines) {
            return false;
        }
        if let Some(state) = &mut self.sheet_walk {
            if !self.measuring {
                state.limit = Some(CompileLimit::Vertices { limit: budget.max });
            }
        } else if !reported {
            self.scene.skipped.push(SkippedEntity {
                kind: kind_of(entity).to_string(),
                reason: super::VERTEX_BUDGET_EXCEEDED.to_string(),
                source: source.clone(),
            });
        }
        true
    }

    fn remaining_vertices(&self) -> usize {
        self.budget.as_ref().map_or(usize::MAX, |budget| budget.max.saturating_sub(budget.counted))
    }

    fn exhaust_vertices(&mut self, entity: &EntityType, source: &EntityRef) {
        if let Some(budget) = &mut self.budget {
            if !budget.exceeded {
                if let Some(state) = &mut self.sheet_walk {
                    if !self.measuring {
                        state.limit = Some(CompileLimit::Vertices { limit: budget.max });
                    }
                } else {
                    self.scene.skipped.push(SkippedEntity {
                        kind: kind_of(entity).to_owned(),
                        reason: super::VERTEX_BUDGET_EXCEEDED.to_owned(),
                        source: source.clone(),
                    });
                }
                budget.exceeded = true;
            }
        }
    }

    /// A drawing view (an insert of model documentation, `view_rep_handle`)
    /// shows only through the viewport it names: neither in model space nor
    /// through another viewport. Model space reports it as skipped.
    fn shows_drawing_view(&mut self, entity: &EntityType) -> bool {
        let EntityType::Insert(insert) = entity else {
            return true;
        };
        let Some(view) = insert.view_rep_handle.filter(|handle| !handle.is_null()) else {
            return true;
        };
        if self.current_viewport == Some(view) {
            return true;
        }
        if !self.sheet {
            self.omit(
                EntityRef { handle: insert.common.handle, insert_path: std::sync::Arc::from([]) },
                "Insert", DiagnosticKind::NotShown, || "drawing view shows only in its layout viewport".into(),
            );
        }
        false
    }

    /// Whether `handle` is an annotative object, or an insert of a block that
    /// holds one: its measured extents are those of the stored representations.
    fn holds_annotative(&mut self, handle: Handle) -> bool {
        let doc = self.doc;
        match doc.get_entity(handle) {
            Some(EntityType::Insert(insert)) => self.block_holds_annotative(&insert.block_name),
            Some(entity) => !super::annotation::representations(doc, entity).is_empty(),
            None => false,
        }
    }

    fn block_holds_annotative(&mut self, name: &str) -> bool {
        let key = name.to_uppercase();
        if let Some(known) = self.annotative_blocks.get(&key) {
            return *known;
        }
        // In place first, so a block that inserts itself ends the walk.
        self.annotative_blocks.insert(key.clone(), false);
        let doc = self.doc;
        let held = doc.block_records.get(name).is_some_and(|record| {
            record.entity_handles.iter().any(|h| self.holds_annotative(*h))
        });
        self.annotative_blocks.insert(key, held);
        held
    }

    /// `true` when the viewport being drawn cannot show `handle`, a top-level
    /// model entity: its measured extents, mapped to paper, miss the paper box
    /// of the viewport's clip boundary.
    fn outside_viewport(&self, handle: Handle) -> bool {
        self.measured_outside_viewport((handle, handle))
    }

    /// [`Self::outside_viewport`] for `child`, an entity of the block of the
    /// top-level insert `insert`. A model often sits in one big insert (a bound
    /// reference), which the top-level test alone cannot skip.
    fn child_outside_viewport(&self, insert: Handle, child: Handle) -> bool {
        self.measured_outside_viewport((insert, child))
    }

    fn measured_outside_viewport(&self, key: (Handle, Handle)) -> bool {
        let Some(cull) = &self.viewport_cull else {
            return false;
        };
        let Some(measured) = self.model_bounds.get(cull.bounds) else {
            return false;
        };
        let Some(&(min, max)) = measured.boxes.get(&key) else {
            return false;
        };
        // Paper box of the model box: centre mapped, half extents through the
        // absolute linear part (exact for an affine map).
        let center = cull.to_paper.apply((min + max) * 0.5);
        let half = (max - min) * 0.5;
        let reach_x = cull.axes[0].x.abs() * half.x
            + cull.axes[1].x.abs() * half.y
            + cull.axes[2].x.abs() * half.z;
        let reach_y = cull.axes[0].y.abs() * half.x
            + cull.axes[1].y.abs() * half.y
            + cull.axes[2].y.abs() * half.z;
        // Complex linetype marks around the curve, in paper units: offsets
        // and text drawn without a glyph transform keep their measured size
        // on paper, shapes scale with the viewport. Both grow with the
        // pattern scale.
        let decoration = match measured.reach.get(&key) {
            Some(&reach) => {
                let viewport_scale = cull
                    .axes
                    .iter()
                    .map(|axis| axis.length())
                    .fold(0.0, f64::max);
                let pattern = if measured.pattern_scale.abs() > 1e-12 {
                    self.pattern_scale.abs() / measured.pattern_scale.abs()
                } else {
                    f64::INFINITY
                };
                reach * pattern * viewport_scale.max(1.0)
            }
            None => 0.0,
        };
        let reach_x = reach_x + decoration;
        let reach_y = reach_y + decoration;
        if !(center.x.is_finite()
            && center.y.is_finite()
            && reach_x.is_finite()
            && reach_y.is_finite())
        {
            return false;
        }
        let (low, high) = (cull.low, cull.high);
        let slack = 1e-9 * (high.x - low.x).abs().max((high.y - low.y).abs()).max(1.0);
        center.x + reach_x < low.x - slack
            || center.x - reach_x > high.x + slack
            || center.y + reach_y < low.y - slack
            || center.y - reach_y > high.y + slack
    }

    /// Measure [`Self::model_bounds`] for the current visual style, from the
    /// second model viewport of a sheet on: draw each top-level model entity
    /// alone into a scratch scene and keep the extents of what it emitted.
    /// Returns the index of those extents, `None` while already measuring.
    /// Font lookups made here are forgotten, so the scene records exactly the
    /// fonts of what the viewports draw.
    fn measure_model_bounds(&mut self) -> Option<usize> {
        if self.measuring {
            return None;
        }
        if let Some(index) = self
            .model_bounds
            .iter()
            .position(|measured| measured.visual == self.visual)
        {
            return Some(index);
        }
        let mut bounds = HashMap::new();
        let mut reach: HashMap<(Handle, Handle), f64> = HashMap::new();
        let Some(record) = self.doc.block_records.get("*Model_Space") else {
            self.model_bounds.push(MeasuredBounds {
                visual: self.visual.clone(),
                pattern_scale: self.pattern_scale,
                boxes: bounds,
                reach,
            });
            return Some(self.model_bounds.len() - 1);
        };
        let handles = self.ordered_handles(record);
        let scratch = Scene {
            strokes: Vec::new(),
            fills: Vec::new(),
            glyphs: Vec::new(),
            pictures: Vec::new(),
            fallbacks: Vec::new(),
            skipped: Vec::new(),
            fonts: Vec::new(),
            missing_fonts: Vec::new(),
            dash_vertices: 0,
            patterns: Vec::new(),
            visual_style: self.scene.visual_style.clone(),
            model_lineweight_px_per_mm: self.scene.model_lineweight_px_per_mm,
            sheet_units_per_mm: self.scene.sheet_units_per_mm,
        };
        let saved_scene = std::mem::replace(&mut self.scene, scratch);
        let saved_budget = self.budget.take();
        let measure_max = saved_budget.as_ref().map(|budget| budget.max);
        let known_fonts: HashSet<String> = self.fonts.keys().cloned().collect();
        // Fonts looked up inside xrefs while measuring, like the drawing's own,
        // are looked up again when drawn, so their misses reach the scene.
        let known_xref_fonts: HashMap<DocId, HashSet<String>> = self
            .other_docs
            .iter()
            .map(|(id, caches)| (*id, caches.fonts.keys().cloned().collect()))
            .collect();
        // Measured with every layer thawed: an entity frozen in the viewport
        // that triggers the measure may show in the next one.
        let saved_frozen = std::mem::take(&mut self.viewport_frozen);
        // Curves are measured continuous (see `Self::measured_marks`): dashes
        // do not move a curve's extents, and the viewport's pattern scale,
        // applied here to model units, would cut every dashed curve into
        // thousands of strokes for nothing.
        self.measuring = true;
        let saved_block_scale = std::mem::replace(&mut self.block_scale, 1.0);
        self.stack.insert("*model_space".to_string());
        for handle in handles {
            let Some(entity) = self.doc.get_entity(handle) else {
                continue;
            };
            // Each entity is measured under its own budget, the compile's:
            // the scratch scene then never holds more than that. An entity too
            // big to measure gives culling up for the sheet (no extents at
            // all), and the viewports draw under the normal budget.
            self.budget = measure_max.map(VertexBudget::new);
            self.draw(entity, &Frame::model(), &Transform::identity(), &[]);
            if self.budget.as_ref().is_some_and(|budget| budget.exceeded) {
                bounds.clear();
                reach.clear();
                break;
            }
            if let Some(extent) = scene_extent(&self.scene) {
                bounds.insert((handle, handle), extent);
            }
            let (owners, ambiguous) = self.attribute_owners(entity);
            child_extents(&self.scene, handle, &owners, &mut bounds);
            for child in ambiguous {
                bounds.insert((handle, child), UNBOUNDED);
            }
            for (source, distance) in self.decorated_sources.drain(..) {
                let mut keys = vec![(handle, handle)];
                if source.insert_path.first() == Some(&handle) {
                    keys.push((handle, child_of(&source, &owners)));
                }
                for key in keys {
                    let entry = reach.entry(key).or_insert(0.0);
                    *entry = entry.max(distance);
                }
            }
            self.scene.strokes.clear();
            self.scene.fills.clear();
            self.scene.glyphs.clear();
            self.scene.pictures.clear();
            self.scene.fallbacks.clear();
            self.scene.skipped.clear();
        }
        self.stack.remove("*model_space");
        self.block_scale = saved_block_scale;
        self.measuring = false;
        self.decorated_sources.clear();
        self.viewport_frozen = saved_frozen;
        self.fonts.retain(|name, _| known_fonts.contains(name));
        self.foreign_mark_fonts.clear();
        // Each cache is trimmed on its own: the order reaches nothing.
        self.other_docs.iter_mut().for_each(|(id, caches)| match known_xref_fonts.get(id) {
            Some(known) => caches.fonts.retain(|name, _| known.contains(name)),
            None => caches.fonts.clear(),
        });
        self.scene = saved_scene;
        self.budget = saved_budget;
        self.model_bounds.push(MeasuredBounds {
            visual: self.visual.clone(),
            pattern_scale: self.pattern_scale,
            boxes: bounds,
            reach,
        });
        Some(self.model_bounds.len() - 1)
    }

    /// While measuring, a curve is drawn continuous: its dashes all lie on
    /// it. The text and shapes of a complex linetype do not, so how far they
    /// reach from the curve is noted with their source instead. `along`
    /// gives the curve as a polyline. Returns the marks to draw with.
    fn measured_marks(
        &mut self,
        marks: Vec<super::style::PatternMark>,
        along: impl FnOnce() -> Vec<Vector3>,
        entity: &EntityType,
        frame: &Frame,
        source: &EntityRef,
    ) -> Vec<super::style::PatternMark> {
        if !self.measuring {
            return marks;
        }
        if marks.iter().any(is_complex_mark) {
            let distance = self.decoration_reach(&along(), &marks, entity, frame, source);
            self.decorated_sources.push((source.clone(), distance));
        }
        Vec::new()
    }

    /// `marks` without unavailable shapes and shape-file text. Their elements
    /// keep their length (the dashes stay where they were); only a missing file
    /// goes to [`Scene::missing_fonts`]. When nothing visible is
    /// left but dots and gaps, an empty pattern draws the curve continuous
    /// rather than as a sparse row of dots or nothing at all.
    fn drawable_marks(
        &mut self,
        mut marks: Vec<super::style::PatternMark>,
        entity: &EntityType,
    ) -> Vec<super::style::PatternMark> {
        let mut dropped = false;
        for mark in &mut marks {
            if !is_complex_mark(mark) || (mark.text.is_some() && self.defer_text()) {
                continue;
            }
            let saved = self.mark_style_scope.replace(mark.style_scope);
            let style = mark.style_name.as_ref();
            let available = match (self.font_for(style), mark.shape_number) {
                (Some(FaceFont::Shape { font, .. }), Some(number)) => font.contains_number(number),
                (Some(_), None) => true,
                (Some(_), Some(_)) => false,
                (None, _) => {
                    self.note_missing_shape_file(style);
                    false
                }
            };
            self.mark_style_scope = saved;
            if !available {
                mark.text = None;
                mark.shape_number = None;
                dropped = true;
            }
        }
        let visible = marks
            .iter()
            .any(|mark| mark.length > 1e-12 || is_complex_mark(mark));
        if dropped {
            self.diagnostic(entity.common().handle, kind_of(entity), DiagnosticKind::FontStandIn);
            if !visible {
                return Vec::new();
            }
        }
        marks
    }

    fn note_missing_shape_file(&mut self, style_name: &str) {
        let file = super::style::text_style(self.style_owner(), style_name)
            .map(|style| style.font_file.as_str())
            .filter(|file| !file.is_empty())
            .unwrap_or(style_name);
        let name = lower_file_name(file);
        if !self.scene.missing_fonts.contains(&name) {
            self.scene.missing_fonts.push(name);
        }
    }

    /// How far the text and shapes of `marks` reach from the point of the
    /// curve they are placed at: for each mark, the length of its offset plus
    /// the farthest point of its drawing from the offset anchor (the two scale
    /// differently with a viewport). Each complex mark is drawn once at the
    /// start of `points` and removed again. Wherever a mark lands along the
    /// curve it is the same drawing turned about that point, so the distance
    /// holds for every repeat.
    fn decoration_reach(
        &mut self,
        points: &[Vector3],
        marks: &[super::style::PatternMark],
        entity: &EntityType,
        frame: &Frame,
        source: &EntityRef,
    ) -> f64 {
        let Some((position, tangent)) = point_along(points, 0.0) else {
            return 0.0;
        };
        let side = Vector3::new(-tangent.y, tangent.x, 0.0);
        let mut reach: f64 = 0.0;
        for mark in marks.iter().filter(|mark| is_complex_mark(mark)) {
            let stroke_from = self.scene.strokes.len();
            let fill_from = self.scene.fills.len();
            let glyph_from = self.scene.glyphs.len();
            self.place_mark(position, tangent, mark, entity, frame, source.clone());
            let anchor = position + tangent * mark.offset_along + side * mark.offset_perp;
            let mut drawing: f64 = 0.0;
            let mut grow = |point: Vector3| drawing = drawing.max((point - anchor).length());
            for stroke in &self.scene.strokes[stroke_from..] {
                stroke.points.iter().for_each(|p| grow(*p));
            }
            for fill in &self.scene.fills[fill_from..] {
                fill.triangles.iter().for_each(|p| grow(*p));
            }
            for glyph in &self.scene.glyphs[glyph_from..] {
                if let Some((low, high)) = glyph_extent(glyph) {
                    for corner in box_corners(low, high) {
                        grow(corner);
                    }
                }
            }
            self.scene.strokes.truncate(stroke_from);
            self.scene.fills.truncate(fill_from);
            self.scene.glyphs.truncate(glyph_from);
            reach = reach.max((anchor - position).length() + drawing);
        }
        if reach.is_finite() {
            reach
        } else {
            f64::INFINITY
        }
    }

    fn draw(
        &mut self,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        path: &[Handle],
    ) {
        if self.text_halted || (!self.measuring && self.sheet_walk.as_ref().is_some_and(|state| state.limit.is_some())) {
            return;
        }
        let saved = self.active_transform;
        self.active_transform = *transform;
        let rank = (!self.measuring).then(|| {
            self.order += 1;
            self.order
        });
        let from = self.order_mark();
        let shown = match &self.annotation {
            Some(view) => {
                let x = transform.apply_rotation(Vector3::UNIT_X);
                super::annotation::resolve(self.doc, view, entity, x.y.atan2(x.x))
            }
            None => super::annotation::Shown::AsStored,
        };
        match shown {
            super::annotation::Shown::AsStored => self.draw_inner(entity, frame, transform, path),
            super::annotation::Shown::Hidden(scale) => self.omit_at(entity, path, DiagnosticKind::AnnotativeScale,
                || format!("annotative, with no representation at {scale}")),
            super::annotation::Shown::As(drawn) => {
                // Its parts are already at this scale.
                let view = self.annotation.take();
                let resolved = std::mem::replace(&mut self.annotation_resolved, true);
                self.draw_inner(&drawn, frame, transform, path);
                self.annotation_resolved = resolved;
                self.annotation = view;
            }
        }
        if let Some(rank) = rank {
            if !self.text_halted {
                self.cut_pending_strokes(from[0]);
                self.stamp_order(rank, from, entity.common().handle);
            }
        }
        self.active_transform = saved;
    }

    fn cut_pending_strokes(&mut self, from: usize) {
        let strokes = &mut self.scene.strokes;
        // Children stamped already have passed through these active cuts.
        // Work inward-to-outward just as when clipping a finished insert.
        for cut in self.stroke_cuts.iter().rev() {
            if !strokes[from..].iter().any(|stroke| {
                stroke.order == 0 && cut.polygon.classify(stroke_bounds(stroke)) != Cut::Keep
            }) {
                continue;
            }
            self.pending_strokes.extend(strokes.drain(from..));
            for stroke in self.pending_strokes.drain(..) {
                if stroke.order == 0 {
                    cut.emit(strokes, stroke, &self.patterns.elements, self.curve_samples, &mut self.segment_stops);
                } else {
                    strokes.push(stroke);
                }
            }
        }
    }

    /// Current length of the four primitive lists, for [`Self::stamp_order`].
    fn order_mark(&self) -> [usize; 6] {
        [
            self.scene.strokes.len(),
            self.scene.fills.len(),
            self.scene.glyphs.len(),
            self.scene.pictures.len(),
            self.sheet_walk.as_ref().map_or(0, |state| state.fills.len()),
            self.sheet_walk.as_ref().map_or(0, |state| state.pictures.len()),
        ]
    }

    fn cut_mark(&self) -> Option<([usize; 6], usize, usize)> {
        let state = self.sheet_walk.as_ref()?;
        Some((self.order_mark(), state.text.len(), state.sources.len()))
    }

    fn compact_cut_sources(&mut self, from: Option<([usize; 6], usize, usize)>) {
        let Some(([strokes, fills, glyphs, pictures, outlines, rasters], text, first)) = from else {
            return;
        };
        let Some(state) = &mut self.sheet_walk else { return; };
        if first == state.sources.len() {
            return;
        }
        let kept: HashSet<u32> = self.scene.strokes[strokes..].iter().map(|p| p.order)
            .chain(self.scene.fills[fills..].iter().map(|p| p.order))
            .chain(self.scene.glyphs[glyphs..].iter().map(|p| p.order))
            .chain(self.scene.pictures[pictures..].iter().map(|p| p.order))
            .chain(state.fills[outlines..].iter().map(|p| p.order))
            .chain(state.pictures[rasters..].iter().map(|p| p.order))
            .chain(state.text[text..].iter().map(|p| p.order))
            .collect();
        let mut next = first;
        for old in first..state.sources.len() {
            let rank = state.sources[old].0;
            if kept.contains(&rank) {
                state.sources.swap(next, old);
                next += 1;
            } else {
                state.glyph_clips.remove(&rank);
            }
        }
        state.sources.truncate(next);
    }

    /// Gives `rank` to the primitives pushed since `from` that have none yet.
    /// Entities drawn inside this one (the children of an INSERT, the model
    /// seen through a viewport) stamped theirs already and keep them.
    fn stamp_order(&mut self, rank: u32, from: [usize; 6], handle: Handle) {
        fn stamp<'a>(orders: impl Iterator<Item = &'a mut u32>, rank: u32) -> bool {
            let mut wrote = false;
            for order in orders.filter(|order| **order == 0) {
                *order = rank;
                wrote = true;
            }
            wrote
        }
        let scene = &mut self.scene;
        let [strokes, fills, glyphs, pictures, outlines, rasters] = from;
        let wrote_glyphs = stamp(scene.glyphs.iter_mut().skip(glyphs).map(|i| &mut i.order), rank);
        let mut wrote = stamp(scene.strokes.iter_mut().skip(strokes).map(|i| &mut i.order), rank)
            | stamp(scene.fills.iter_mut().skip(fills).map(|i| &mut i.order), rank)
            | stamp(scene.pictures.iter_mut().skip(pictures).map(|i| &mut i.order), rank)
            | wrote_glyphs;
        if let Some(state) = &mut self.sheet_walk {
            wrote |= stamp(state.fills.iter_mut().skip(outlines).map(|i| &mut i.order), rank)
                | stamp(state.pictures.iter_mut().skip(rasters).map(|i| &mut i.order), rank);
            if wrote_glyphs && !state.clips.is_empty() {
                state.glyph_clips.insert(rank, std::sync::Arc::clone(&state.clips));
            }
        }
        if wrote {
            if let Some(source) = self.provenance(handle) {
                if let Some(state) = &mut self.sheet_walk {
                    state.sources.push((rank, source));
                }
            }
        }
    }

    fn draw_inner(
        &mut self,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        path: &[Handle],
    ) {
        // An invisible viewport hides its frame only: a drawing view's
        // viewport is invisible and still shows its view.
        if entity.common().invisible && !(self.sheet && matches!(entity, EntityType::Viewport(_))) {
            self.diagnostic(entity.common().handle, kind_of(entity), DiagnosticKind::Invisible);
            return;
        }
        let (layer, row) = self.layer(entity.common(), frame);
        // A viewport's layer governs the boundary, not the model view.
        if !matches!(entity, EntityType::Viewport(_)) {
            if let Some(omission) = self.layer_omission(layer, row) {
                // Off and Defpoints by name hide only ink on that layer.
                // Frozen and an explicit no-plot flag also suppress the holder.
                let traverse = matches!(omission, LayerOmission::Off | LayerOmission::Defpoints)
                    && matches!(entity, EntityType::Insert(_) | EntityType::Dimension(_));
                if !traverse {
                    let (reason, kind) = omission.report();
                    if self.sheet_walk.is_some() {
                        self.diagnostic(entity.common().handle, kind_of(entity), kind);
                    } else {
                        let reason = format!("layer {layer} {reason}");
                        self.omit_at(entity, path, kind, || reason);
                    }
                    return;
                }
            }
        }
        // The drawing's dynamic dimensional constraints use this reserved
        // display layer. Annotational dimensions on normal layers still plot.
        if self.skip_non_plot_layers
            && matches!(entity, EntityType::Dimension(_))
            && layer.rsplit('|').next().is_some_and(|name| name.eq_ignore_ascii_case("*ADSK_CONSTRAINTS"))
        {
            return;
        }
        if let Some(window) = self.active_window {
            let outside = super::view_bounds::cheap_bounds(entity, transform)
                .is_some_and(|bounds| !window.overlaps(bounds));
            // Complex linetype letters and shapes may reach beyond the
            // geometry's box, including when the pattern is inherited.
            if outside && (!self.visual.linetypes
                || super::style::patterned_linetype(self.look(), entity.common(), frame)
                    .is_none_or(|(_, pattern)| pattern.elements.iter().all(|element| element.complex.is_none())))
            {
                return;
            }
        }
        let source = self.source_at(entity.common().handle, path);
        if self.budget_spent(entity, &source) {
            return;
        }
        match entity {
            EntityType::Line(line) => {
                if self.skip_non_plot_layers && line.thickness != 0.0 {
                    let offset = line.normal.normalize() * line.thickness;
                    let edge = [line.start, line.end, line.end + offset, line.start + offset, line.start]
                        .map(|point| transform.apply(point));
                    self.emit_dedicated(&edge, entity, frame, source);
                    return;
                }
                let points = [line.start, line.end].map(|point| transform.apply(point));
                if (points[1] - points[0]).length_squared() <= 1e-18 {
                    // Both ends coincide: AutoCAD shows a dot, like a POINT.
                    self.emit_dot(&points[..1], entity, frame, source);
                } else {
                    self.emit_dedicated(&points, entity, frame, source);
                }
            }
            EntityType::LwPolyline(poly) => {
                if has_width(poly) {
                    if self.look().header().fill_mode {
                        let continuous = lw_pattern_continues(poly, self.skip_non_plot_layers);
                        let restart = self.restarts_pattern(entity, frame, continuous);
                        let next = self.starts_closed_pattern_at_next_vertex(entity, frame, poly.is_closed && continuous);
                        let band = wide_polyline(
                            lwpolyline_wide_segments(poly), poly.normal, poly.is_closed, restart, next, transform,
                        );
                        self.emit_wide_polyline(band, entity, frame, source);
                    } else {
                        self.emit_lwpolyline(poly, transform, entity, frame, source);
                    }
                    return;
                }
                self.emit_lwpolyline(poly, transform, entity, frame, source);
            }
            EntityType::Circle(circle) => {
                let curve = transform_curve(transform, circle_curve(circle));
                let points = world(transform, circle_points(circle));
                self.emit_analytic(&[curve], &points, entity, frame, source);
            }
            EntityType::Arc(arc) => {
                let curve = transform_curve(transform, arc_curve(arc));
                let points = world(transform, arc_points(arc));
                self.emit_analytic(&[curve], &points, entity, frame, source);
            }
            EntityType::Ellipse(ellipse) => {
                let Some(curve) = ellipse_curve(ellipse) else {
                    return;
                };
                let curve = transform_curve(transform, curve);
                let points = world(transform, ellipse_points(ellipse));
                self.emit_analytic(&[curve], &points, entity, frame, source);
            }
            EntityType::Spline(spline) => {
                if !self.skip_non_plot_layers && self.look().header().spline_frame && spline.control_points.len() >= 2 {
                    let frame_points = world(transform, spline.control_points.clone());
                    self.emit_dedicated(&frame_points, entity, frame, source.clone());
                }
                let mut points = world(transform, spline_points(spline));
                let mut curves: Vec<Curve> = spline_curves(spline)
                    .into_iter()
                    .map(|curve| transform_curve(transform, curve))
                    .collect();
                if spline.flags.closed || spline.cv_frame_visible {
                    if points.len() >= 2 {
                        points.push(points[0]);
                    }
                    close_curve_gap(&mut curves);
                }
                // A plot runs the pattern of a closed spline from the seam
                // to the seam, as along a curve with two ends.
                self.seam_ends = self.skip_non_plot_layers;
                if curves.is_empty() {
                    self.emit_dedicated(&points, entity, frame, source);
                } else {
                    self.emit_analytic(&curves, &points, entity, frame, source);
                }
                self.seam_ends = false;
            }
            EntityType::Helix(helix) => {
                let curves: Vec<Curve> = spline_curves(&helix.spline)
                    .into_iter()
                    .map(|curve| transform_curve(transform, curve))
                    .collect();
                let points = world(transform, spline_points(&helix.spline));
                if curves.is_empty() {
                    self.emit_dedicated(&points, entity, frame, source.clone());
                } else {
                    self.emit_analytic(&curves, &points, entity, frame, source.clone());
                }
                let height = helix.turns * helix.turn_height;
                let axis = helix.axis_vector;
                if axis.length_squared() > 1e-18 && height.abs() > 1e-12 {
                    let end = helix.axis_base_point + axis.normalize() * height;
                    let axis_points = world(transform, vec![helix.axis_base_point, end]);
                    self.emit_dedicated(&axis_points, entity, frame, source);
                }
            }
            EntityType::Point(point) => {
                let mut size = self.look().header().point_display_size;
                if size <= 1e-9 {
                    size = 1.0;
                }
                let mode = self.look().header().point_display_mode;
                let plotted = self.skip_non_plot_layers;
                let hairline = plotted.then(|| {
                    let mut style = resolve_style(self.look(), entity.common(), frame, &self.visual,
                        self.sheet, self.plot_weight_scale);
                    style.lineweight_mm = 0.0;
                    self.styles.share(style)
                });
                for chain in point_chains(point, mode, size, plotted) {
                    let points = world(transform, chain);
                    if points.len() >= 2 && (points[1] - points[0]).length_squared() <= 1e-18 {
                        self.emit_dot(&points, entity, frame, source.clone());
                    } else if let Some(style) = &hairline {
                        self.emit_plain(&points, &[], std::sync::Arc::clone(style), source.clone());
                    } else {
                        self.emit_dedicated(&points, entity, frame, source.clone());
                    }
                }
                if mode & 32 != 0 {
                    let half = size.abs().max(1e-6) * 0.5;
                    let basis = Matrix3::arbitrary_axis(point.normal);
                    let curve = Curve::Elliptic {
                        center: point.location,
                        u: basis * Vector3::UNIT_X * half,
                        v: basis * Vector3::UNIT_Y * half,
                        start: 0.0,
                        sweep: std::f64::consts::TAU,
                    };
                    let samples = world(transform, sample_curve(&curve, 16));
                    let curve = transform_curve(transform, curve);
                    if let Some(style) = hairline {
                        let paint = StrokePaint { style, marks: Vec::new(), lengths: Vec::new() };
                        self.emit_analytic_painted(&[curve], &samples, entity, frame, source.clone(), &paint);
                    } else {
                        self.emit_analytic(&[curve], &samples, entity, frame, source.clone());
                    }
                }
            }
            EntityType::Polyline2D(poly) => {
                if self.skip_non_plot_layers && poly.flags.is_spline_fit() {
                    self.diagnostic(source.handle, kind_of(entity), DiagnosticKind::GeometryStandIn);
                }
                if !self.skip_non_plot_layers && poly.flags.is_spline_fit() && self.look().header().spline_frame {
                    let ocs = Matrix3::arbitrary_axis(poly.normal);
                    let controls = poly.vertices.iter().filter(|v| spline_control(v.flags.bits()))
                        .map(|v| ocs * Vector3::new(v.location.x, v.location.y, poly.elevation));
                    self.emit_spline_frame(controls, poly.is_closed(), entity, frame, transform, source.clone());
                }
                if polyline2d_has_width(poly) {
                    if self.look().header().fill_mode {
                        let continuous = old_polyline_pattern_continues(poly, self.skip_non_plot_layers);
                        let restart = self.restarts_pattern(entity, frame, continuous);
                        let next = self.starts_closed_pattern_at_next_vertex(entity, frame, poly.is_closed() && continuous);
                        let band = wide_polyline(
                            polyline2d_wide_segments(poly), poly.normal, poly.is_closed(), restart, next, transform,
                        );
                        self.emit_wide_polyline(band, entity, frame, source);
                    } else {
                        self.emit_polyline2d(poly, transform, entity, frame, source);
                    }
                    return;
                }
                self.emit_polyline2d(poly, transform, entity, frame, source);
            }
            EntityType::Polyline(poly) => {
                let fitted = poly.flags.is_spline_fit();
                if self.skip_non_plot_layers && fitted {
                    self.diagnostic(source.handle, kind_of(entity), DiagnosticKind::GeometryStandIn);
                }
                if fitted && self.look().header().spline_frame && (!self.skip_non_plot_layers || poly.flags.is_3d()) {
                    let controls = poly.vertices.iter().filter(|v| spline_control(v.flags.bits())).map(|v| v.location);
                    self.emit_spline_frame(controls, poly.flags.is_closed(), entity, frame, transform, source.clone());
                }
                let mut points: Vec<Vector3> = poly.vertices.iter()
                    .filter(|v| !fitted || !spline_control(v.flags.bits()))
                    .map(|v| v.location).collect();
                if poly.flags.is_closed() && points.len() >= 2 {
                    points.push(points[0]);
                }
                let continuous = poly.flags.bits() & crate::entities::PolylineFlags::LINETYPE_CONTINUOUS.bits() != 0;
                self.emit_polyline_chain(&world(transform, points), entity, frame, source, continuous);
            }
            EntityType::Polyline3D(poly) => {
                let fitted = poly.flags.spline_fit;
                if self.skip_non_plot_layers && fitted {
                    self.diagnostic(source.handle, kind_of(entity), DiagnosticKind::GeometryStandIn);
                }
                if fitted && self.look().header().spline_frame {
                    let controls = poly.vertices.iter().filter(|v| spline_control(v.flags as u8)).map(|v| v.position);
                    self.emit_spline_frame(controls, poly.flags.closed, entity, frame, transform, source.clone());
                }
                let mut points: Vec<Vector3> = poly.vertices.iter()
                    .filter(|v| !fitted || !spline_control(v.flags as u8))
                    .map(|v| v.position).collect();
                if poly.flags.closed && points.len() >= 2 {
                    points.push(points[0]);
                }
                self.emit_polyline_chain(&world(transform, points), entity, frame, source, poly.flags.linetype_continuous);
            }
            EntityType::Solid(solid) => {
                let basis = Matrix3::arbitrary_axis(solid.normal);
                let corners: Vec<Vector3> = solid
                    .boundary_corners()
                    .into_iter()
                    .map(|corner| basis * corner)
                    .collect();
                let corners = world(transform, corners);
                if self.look().header().fill_mode {
                    self.emit_fill(&fan_triangles(&corners), entity, frame, source, false);
                } else if corners.len() >= 2 {
                    let mut outline = corners;
                    outline.push(outline[0]);
                    self.emit_dedicated(&outline, entity, frame, source);
                }
            }
            EntityType::Face3D(face) => {
                let corners = [
                    face.first_corner,
                    face.second_corner,
                    face.third_corner,
                    face.fourth_corner,
                ];
                let hidden = [
                    face.invisible_edges.is_first_invisible(),
                    face.invisible_edges.is_second_invisible(),
                    face.invisible_edges.is_third_invisible(),
                    face.invisible_edges.is_fourth_invisible(),
                ];
                if self.visual.edges != visual_style::EdgeMode::None {
                    for index in 0..4 {
                        if hidden[index] {
                            continue;
                        }
                        let start = corners[index];
                        let end = corners[(index + 1) % 4];
                        if (end - start).length_squared() <= 1e-18 {
                            continue;
                        }
                        let points = world(transform, vec![start, end]);
                        self.emit_dedicated(&points, entity, frame, source.clone());
                    }
                }
                if self.visual.faces != visual_style::FaceShading::None
                    || self.visual.hidden_removal
                {
                    let mut ring = corners
                        .into_iter()
                        .map(|corner| transform.apply(corner))
                        .collect::<Vec<_>>();
                    if ring[3] == ring[2] {
                        ring.pop();
                    }
                    self.emit_fill(&fan_triangles(&ring), entity, frame, source, false);
                }
            }
            EntityType::Wipeout(wipeout) => {
                let corners = wipeout.corners();
                let clip = wipeout_boundary(wipeout);
                let inverted = wipeout.clip_mode == crate::entities::WipeoutClipMode::Inside;
                if wipeout.flags.contains(crate::entities::WipeoutDisplayFlags::SHOW_IMAGE) {
                    let triangles = wipeout_triangles(&corners, clip.as_deref(), inverted);
                    self.emit_fill(&world(transform, triangles), entity, frame, source.clone(), true);
                }
                if frame_shows(self.look().display.wipeout_frame(), self.skip_non_plot_layers) {
                    if clip.is_none() || inverted {
                        self.draw_image_frame(corners, entity, frame, transform, source.clone());
                    }
                    if let Some(mut ring) = clip {
                        ring.push(ring[0]);
                        self.emit_dedicated(&world(transform, ring), entity, frame, source);
                    }
                }
            }
            EntityType::Hatch(hatch) if hatch.is_mpolygon => {
                self.draw_mpolygon(hatch, entity, frame, transform, source);
            }
            EntityType::Hatch(hatch) if self.skip_non_plot_layers && hatch.plots_empty() => {
                self.omit(source, kind_of(entity), DiagnosticKind::Empty, || "no loop of the OUTER hatch is marked outer or outermost".into());
            }
            EntityType::Hatch(hatch) => {
                let hatch = &*close_open_chains(hatch);
                let hatch = &*chain_edges(hatch);
                if hatch.is_solid || hatch.gradient_color.is_enabled() {
                    let style = self.styles.share(resolve_style(
                        self.look(),
                        entity.common(),
                        frame,
                        &self.visual,
                        self.sheet,
                        self.plot_weight_scale,
                    ));
                    let color_of =
                        |color: crate::types::Color| match color {
                            crate::types::Color::Rgb { r, g, b } => [r, g, b],
                            crate::types::Color::Index(index) => {
                                let (r, g, b) = crate::types::aci_table::aci_to_rgb(index)
                                    .unwrap_or((style.rgb[0], style.rgb[1], style.rgb[2]));
                                [r, g, b]
                            }
                            _ => style.rgb,
                        };
                    let (triangles, colors) = super::hatch_fill::solid_hatch(hatch, &color_of);
                    let triangles = world(transform, triangles);
                    if self.look().header().fill_mode {
                        self.emit_fill_colors(&triangles, colors, entity, frame, source, false);
                    } else {
                        self.emit_hatch_boundary(hatch, entity, frame, transform, &source);
                    }
                    return;
                }
                let limit = crate::entities::modification::explode::MAX_HATCH_PATTERN_LINES;
                let cap = self.max_hatch_pattern_lines.map_or(limit, |cap| cap.min(limit));
                let cropped = match self.active_window {
                    Some(bounds) => match super::hatch_window::crop(hatch, transform, bounds, cap) {
                        Ok(cropped) => cropped,
                        Err(_invalid_boundary) => {
                            self.substitution(source.clone(), kind_of(entity), DiagnosticKind::ClipStandIn);
                            None
                        }
                    },
                    None => None,
                };
                let Some(lines) =
                    crate::entities::modification::explode::explode_hatch_bounded(
                        cropped.as_ref().unwrap_or(hatch), cap, !self.skip_non_plot_layers,
                    )
                else {
                    if cap < limit {
                        // Over the caller's density cap (#1081): a light fill
                        // of the area stands in for the pattern.
                        let (triangles, _) =
                            super::hatch_fill::solid_hatch(hatch, &|_| [0, 0, 0]);
                        if triangles.len() >= 3 {
                            let from = self.order_mark();
                            self.emit_fill(&world(transform, triangles), entity, frame, source.clone(), false);
                            for fill in &mut self.scene.fills[from[1]..] {
                                fill.style = self.styles.edit(&fill.style, |style| style.opacity *= 0.35);
                            }
                            if let Some(state) = &mut self.sheet_walk {
                                for fill in &mut state.fills[from[4]..] {
                                    fill.style = self.styles.edit(&fill.style, |style| style.opacity *= 0.35);
                                }
                            }
                            self.substitution(source, kind_of(entity), DiagnosticKind::HatchSolidStandIn);
                            return;
                        }
                    }
                    // Too dense to generate (see `MAX_HATCH_PATTERN_LINES`):
                    // draw the boundary and say the pattern is approximated.
                    self.emit_hatch_boundary(hatch, entity, frame, transform, &source);
                    self.substitution(source, kind_of(entity), DiagnosticKind::GeometryStandIn);
                    return;
                };
                if lines.is_empty() {
                    if !has_drawable_pattern_line(hatch) {
                        // No usable definition line: the boundary stands in
                        // for the pattern, reported as approximated.
                        self.emit_hatch_boundary(hatch, entity, frame, transform, &source);
                        self.substitution(source, kind_of(entity), DiagnosticKind::GeometryStandIn);
                    }
                    // Otherwise no pattern line crosses the boundary (a
                    // region smaller than the line spacing): AutoCAD draws
                    // nothing there either.
                    return;
                }
                // In a plot the lines have no dashes but those of the hatch.
                let unbroken = self.skip_non_plot_layers.then(|| self.stroke_paint(entity, frame, Vec::new()));
                for (index, line) in lines.into_iter().enumerate() {
                    // A hatch can hold up to a million lines: keep the budget
                    // checked while they are emitted, not only before.
                    if index % 1024 == 1023 && self.budget_spent(entity, &source) {
                        return;
                    }
                    match line {
                        EntityType::Line(segment) => {
                            let points = [segment.start, segment.end].map(|point| transform.apply(point));
                            match &unbroken {
                                Some(paint) => self.emit_path_painted(&points, entity, frame, source.clone(), DrawPath::Dedicated, paint),
                                None => self.emit_dedicated(&points, entity, frame, source.clone()),
                            }
                        }
                        // The zero-length dashes of a dotted pattern.
                        EntityType::Point(dot) => {
                            let points = world(transform, vec![dot.location]);
                            self.emit_dot(&points, entity, frame, source.clone());
                        }
                        _ => {}
                    }
                }
            }
            EntityType::Text(text) => {
                let decoded;
                let (value, lines) = if self.defer_text() {
                    (text.value.as_str(), &[][..])
                } else {
                    decoded = crate::entities::mtext_format::decode_single_line(&text.value);
                    (decoded.text.as_str(), decoded.lines.as_slice())
                };
                self.draw_label(
                    &super::text_draw::GlyphLabel {
                        text: value,
                        shape_number: None,
                        insertion: text.insertion_point,
                        alignment: text.alignment_point.unwrap_or(text.insertion_point),
                        use_alignment: text.horizontal_alignment
                            != crate::entities::TextHorizontalAlignment::Left
                            || text.vertical_alignment
                                != crate::entities::TextVerticalAlignment::Baseline,
                        height: text.height,
                        rotation: text.rotation,
                        width_factor: text.width_factor,
                        oblique: text.oblique_angle,
                        horizontal: text.horizontal_alignment as u8,
                        vertical: text.vertical_alignment as u8,
                        normal: text.normal,
                        backward: text.generation_flags & 2 != 0,
                        upside_down: text.generation_flags & 4 != 0,
                        lines,
                    },
                    &text.style,
                    entity,
                    frame,
                    transform,
                    source,
                );
            }
            EntityType::AttributeDefinition(attribute) => {
                if if self.skip_non_plot_layers {
                    frame.in_insert
                        && (!attribute.flags.constant || !self.attribute_shows(attribute.flags.invisible))
                } else {
                    frame.in_insert || attribute.flags.invisible
                } {
                    return;
                }
                let decoded;
                let (text, lines) = if !frame.in_insert {
                    (attribute.tag.as_str(), &[][..])
                } else if self.defer_text() {
                    (attribute.default_value.as_str(), &[][..])
                } else {
                    decoded = crate::entities::mtext_format::decode_single_line(&attribute.default_value);
                    (decoded.text.as_str(), decoded.lines.as_slice())
                };
                self.draw_label(
                    &super::text_draw::GlyphLabel {
                        text,
                        shape_number: None,
                        insertion: attribute.insertion_point,
                        alignment: attribute.alignment_point,
                        use_alignment: attribute.horizontal_alignment as u8 != 0
                            || attribute.vertical_alignment as u8 != 0,
                        height: attribute.height,
                        rotation: attribute.rotation,
                        width_factor: attribute.width_factor,
                        oblique: attribute.oblique_angle,
                        horizontal: attribute.horizontal_alignment as u8,
                        vertical: attribute.vertical_alignment as u8,
                        normal: attribute.normal,
                        backward: attribute.text_generation_flags & 2 != 0,
                        upside_down: attribute.text_generation_flags & 4 != 0,
                        lines,
                    },
                    &attribute.text_style,
                    entity,
                    frame,
                    transform,
                    source,
                );
            }
            EntityType::AttributeEntity(attribute) => {
                if !self.attribute_shows(attribute.flags.invisible) {
                    return;
                }
                if self.defer_text() && attribute.is_multiline {
                    let mut paragraph = attribute.embedded_mtext.as_deref().cloned().unwrap_or_default();
                    if attribute.embedded_mtext.is_none() {
                        paragraph.value.clone_from(&attribute.value);
                        paragraph.style.clone_from(&attribute.text_style);
                        paragraph.height = attribute.height;
                        paragraph.rotation = attribute.rotation;
                        paragraph.normal = attribute.normal;
                    }
                    paragraph.common.clone_from(&attribute.common);
                    paragraph.insertion_point = Matrix3::arbitrary_axis(attribute.normal) * attribute.insertion_point;
                    self.push_paragraph(&paragraph, entity, frame, transform);
                    return;
                }
                let decoded;
                let (text, lines) = if self.defer_text() {
                    (attribute.value.as_str(), &[][..])
                } else if attribute.is_multiline {
                    let text = attribute
                        .embedded_mtext
                        .as_ref()
                        .map(|mtext| mtext.value.as_str())
                        .unwrap_or(attribute.value.as_str());
                    (text, &[][..])
                } else {
                    decoded = crate::entities::mtext_format::decode_single_line(&attribute.value);
                    (decoded.text.as_str(), decoded.lines.as_slice())
                };
                self.draw_label(
                    &super::text_draw::GlyphLabel {
                        text,
                        shape_number: None,
                        insertion: attribute.insertion_point,
                        alignment: attribute.alignment_point,
                        use_alignment: attribute.horizontal_alignment as u8 != 0
                            || attribute.vertical_alignment as u8 != 0,
                        height: attribute.height,
                        rotation: attribute.rotation,
                        width_factor: attribute.width_factor,
                        oblique: attribute.oblique_angle,
                        horizontal: attribute.horizontal_alignment as u8,
                        vertical: attribute.vertical_alignment as u8,
                        normal: attribute.normal,
                        backward: attribute.text_generation_flags & 2 != 0,
                        upside_down: attribute.text_generation_flags & 4 != 0,
                        lines,
                    },
                    &attribute.text_style,
                    entity,
                    frame,
                    transform,
                    source,
                );
            }
            EntityType::Shape(shape) => self.draw_label(
                &super::text_draw::GlyphLabel {
                    text: &shape.shape_name,
                    shape_number: Some(shape.shape_number as u16),
                    insertion: shape.insertion_point,
                    alignment: shape.insertion_point,
                    use_alignment: false,
                    height: shape.size,
                    rotation: shape.rotation,
                    width_factor: shape.relative_x_scale,
                    oblique: shape.oblique_angle,
                    horizontal: 0,
                    vertical: 0,
                    normal: shape.normal,
                    backward: false,
                    upside_down: false,
                    lines: &[],
                },
                &shape.style_name,
                entity,
                frame,
                transform,
                source,
            ),
            EntityType::Tolerance(tolerance) if self.defer_text() => {
                self.defer_tolerance(tolerance, entity, frame, transform);
            }
            EntityType::MText(_)
            | EntityType::Dimension(_)
            | EntityType::Leader(_)
            | EntityType::MultiLeader(_)
            | EntityType::Tolerance(_)
            | EntityType::MLine(_) => self.draw_exploded(entity, frame, transform, path, source),
            EntityType::Table(table) if self.draw_table_block(table, frame, transform, path) => {}
            EntityType::Table(table) => match self.table_with_style_flow(table) {
                Some(up) => self.draw_exploded(
                    &EntityType::Table(Box::new(up)),
                    frame,
                    transform,
                    path,
                    source,
                ),
                None => self.draw_exploded(entity, frame, transform, path, source),
            },
            EntityType::Insert(insert) => self.draw_insert(insert, frame, transform, path),
            EntityType::Block(_) | EntityType::BlockEnd(_) | EntityType::Seqend(_) => {}
            EntityType::Extended(extended) => match &extended.data {
                crate::entities::ExtendedEntityData::LayoutPrintConfig(_)
                | crate::entities::ExtendedEntityData::Format(_)
                | crate::entities::ExtendedEntityData::DynamicBlock(_) => {}
                crate::entities::ExtendedEntityData::Legacy(_) => {
                    self.omit(source, "Legacy", DiagnosticKind::NotShown, || "legacy command is not graphical".into());
                }
                crate::entities::ExtendedEntityData::SectionObject(data) => {
                    self.draw_section_object(data, entity, frame, transform, source);
                }
                crate::entities::ExtendedEntityData::Camera { view_handle } => {
                    self.draw_camera(*view_handle, entity, frame, transform, source);
                }
                crate::entities::ExtendedEntityData::ArcAlignedText(data) => {
                    self.draw_arc_text(data, entity, frame, transform, source);
                }
                crate::entities::ExtendedEntityData::RemoteText(data) => {
                    self.draw_remote_text(data, entity, frame, transform, source);
                }
                crate::entities::ExtendedEntityData::GeoPositionMarker(data) => {
                    self.draw_geo_marker(data, entity, frame, transform, source);
                }
                crate::entities::ExtendedEntityData::PointCloud(data) => {
                    self.draw_point_cloud_box(
                        data.extents_min,
                        data.extents_max,
                        &data.clippings,
                        entity,
                        frame,
                        transform,
                        source,
                    );
                }
                crate::entities::ExtendedEntityData::PointCloudEx(data) => {
                    self.draw_point_cloud_box(
                        data.extents_min,
                        data.extents_max,
                        &[],
                        entity,
                        frame,
                        transform,
                        source,
                    );
                }
                crate::entities::ExtendedEntityData::CoordinationModel(data) => {
                    self.draw_coordination(data, entity, frame, transform, source);
                }
                crate::entities::ExtendedEntityData::Proxy(_)
                | crate::entities::ExtendedEntityData::RegisteredClass(_)
                | crate::entities::ExtendedEntityData::OleFrame(_) => {
                    self.draw_cached_graphics(entity, frame, transform, source);
                }
                #[cfg(feature = "aec")]
                crate::entities::ExtendedEntityData::Aec(data) => {
                    self.draw_aec(data, entity, frame, transform, source);
                }
                #[cfg(feature = "arch")]
                crate::entities::ExtendedEntityData::Arch(data) => {
                    self.draw_arch(data, entity, frame, transform, source);
                }
                #[cfg(feature = "mep")]
                crate::entities::ExtendedEntityData::Mep(data) => {
                    self.draw_aec(data, entity, frame, transform, source);
                }
                #[cfg(feature = "civil")]
                crate::entities::ExtendedEntityData::Civil(data) => {
                    self.draw_aec(data, entity, frame, transform, source);
                }
                #[cfg(feature = "mechanical")]
                crate::entities::ExtendedEntityData::Mechanical(_) => {
                    self.draw_cached_graphics(entity, frame, transform, source);
                }
                #[cfg(feature = "plant")]
                crate::entities::ExtendedEntityData::Plant(_) => {
                    self.draw_cached_graphics(entity, frame, transform, source);
                }
                #[cfg(feature = "map")]
                crate::entities::ExtendedEntityData::Map(_) => {
                    self.draw_cached_graphics(entity, frame, transform, source);
                }
                #[cfg(feature = "raster")]
                crate::entities::ExtendedEntityData::Raster(_) => {
                    self.draw_cached_graphics(entity, frame, transform, source);
                }
            },
            EntityType::Viewport(viewport) => {
                self.draw_viewport(viewport, entity, frame, transform, source);
            }
            EntityType::ViewBorder(border) => {
                self.draw_view_border(border, entity, frame, transform, source);
            }
            EntityType::SectionSymbol(symbol) => {
                self.draw_section_symbol(symbol, entity, frame, transform, source);
            }
            EntityType::Solid3D(solid) => {
                self.draw_acis(&solid.acis_data, entity, frame, transform, source);
            }
            EntityType::Region(region) => {
                self.draw_acis(&region.acis_data, entity, frame, transform, source);
            }
            EntityType::Body(body) => {
                self.draw_acis(&body.acis_data, entity, frame, transform, source);
            }
            EntityType::Surface(surface) => {
                self.draw_acis(&surface.acis_data, entity, frame, transform, source);
            }
            EntityType::Mesh(mesh) => self.draw_mesh_entity(mesh, entity, frame, transform, source),
            EntityType::PolyfaceMesh(mesh) => {
                self.draw_polyface(mesh, entity, frame, transform, source);
            }
            EntityType::PolygonMesh(mesh) => {
                self.draw_polygon_mesh(mesh, entity, frame, transform, source);
            }
            EntityType::Light(light) => self.draw_light(light, entity, frame, transform, source),
            EntityType::RasterImage(image) => {
                self.draw_raster(image, entity, frame, transform, source);
            }
            EntityType::Ole2Frame(frame_entity) => {
                self.draw_ole(frame_entity, entity, frame, transform, source);
            }
            EntityType::Underlay(underlay) => {
                self.draw_underlay(underlay, entity, frame, transform, source);
            }
            EntityType::Ray(ray) => self.draw_ray(ray, entity, frame, transform, source),
            EntityType::XLine(line) => self.draw_xline(line, entity, frame, transform, source),
            EntityType::Unknown(_) => self.draw_cached_graphics(entity, frame, transform, source),
        }
    }

    fn attribute_shows(&self, invisible: bool) -> bool {
        match self.look().header().attribute_visibility {
            0 => false,
            2 => true,
            _ => !invisible,
        }
    }

    fn layer_omission(&self, name: &str, row: Option<&crate::tables::Layer>) -> Option<LayerOmission> {
        if !self.include_hidden_layers && row.is_some_and(|layer| layer.flags.frozen) {
            Some(LayerOmission::Frozen)
        } else if self.skip_non_plot_layers && row.is_some_and(|layer| !layer.is_plottable) {
            Some(LayerOmission::NoPlot)
        } else if !self.viewport_frozen.is_empty() && row.is_some_and(|layer| {
            !layer.handle.is_null() && self.viewport_frozen.contains(&layer.handle)
        }) {
            Some(LayerOmission::ViewportFrozen)
        } else if self.skip_non_plot_layers && name.eq_ignore_ascii_case("Defpoints") {
            Some(LayerOmission::Defpoints)
        } else if !self.include_hidden_layers && row.is_some_and(|layer| layer.flags.off) {
            Some(LayerOmission::Off)
        } else {
            None
        }
    }

    fn draw_viewport(
        &mut self,
        viewport: &crate::entities::Viewport,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        if !self.sheet {
            self.omit(source, "Viewport", DiagnosticKind::NotShown, || "viewport belongs to a layout".into());
            return;
        }
        if self.template_viewports.contains(&viewport.common.handle) {
            self.omit(source, "Viewport", DiagnosticKind::NotShown, || "template viewport of a drawing view".into());
            return;
        }
        let (layer, row) = self.layer(&viewport.common, frame);
        let border_visible = !viewport.common.invisible && self.layer_omission(layer, row).is_none();
        let outline = self.viewport_outline(viewport, frame);
        if !super::sheet::viewport_shows_model(viewport) {
            if viewport.id != 1 && border_visible && self.skip_non_plot_layers
                && viewport.width.abs() > 1e-9 && viewport.height.abs() > 1e-9
                && self.boundary_polygon(outline).is_none()
            {
                self.emit_viewport_border(
                    super::sheet::viewport_rectangle(viewport), viewport.center.z, entity, frame, transform, source,
                );
                return;
            }
            let reason = if viewport.id == 1 {
                "paper-space viewport"
            } else {
                "viewport is off"
            };
            self.omit(source, "Viewport", DiagnosticKind::NotShown, || reason.into());
            return;
        }
        let scale = super::sheet::viewport_scale(viewport);
        let frozen: HashSet<Handle> = viewport.frozen_layers.iter().copied().collect();
        let custom = self.boundary_polygon(outline);
        if !outline.is_null() && custom.is_none() {
            self.diagnostic(viewport.common.handle, "Viewport", DiagnosticKind::ClipStandIn);
        }
        let rect = super::sheet::viewport_rectangle(viewport);
        let clip = super::sheet::map_polygon(transform, custom.as_deref().unwrap_or(&rect));
        let border = (custom.is_none() && border_visible).then_some(rect);
        let center_z = viewport.center.z;
        let length = viewport.view_direction.length();
        let direction = if length.is_finite() && length > 1e-9 {
            viewport.view_direction * (1.0 / length)
        } else {
            Vector3::UNIT_Z
        };
        let to_paper = super::sheet::model_to_paper(viewport, direction).then(transform);
        let record = self.record_id(viewport.common.handle);
        let mut sheet_boundary = None;
        if !self.measuring {
            if let Some(state) = &mut self.sheet_walk {
                let projection = if direction.z > 0.0 && direction.x.hypot(direction.y) <= direction.z * 1e-9
                {
                    ViewportProjection::Plan {
                        origin: to_paper.apply(Vector3::ZERO),
                        axis_x: to_paper.apply_rotation(Vector3::UNIT_X),
                        axis_y: to_paper.apply_rotation(Vector3::UNIT_Y),
                        axis_z: to_paper.apply_rotation(Vector3::UNIT_Z),
                    }
                } else {
                    ViewportProjection::NonPlan
                };
                let ring = if clip.len() > 1 && clip.first() == clip.last() {
                    &clip[..clip.len() - 1]
                } else {
                    &clip[..]
                };
                let boundary = ClipBoundary {
                    source: ClipSource::Viewport(record),
                    sense: ClipSense::KeepInside,
                    polygon: std::sync::Arc::from(ring),
                };
                sheet_boundary = Some(boundary.clone());
                state.viewports.push(ViewportShowing { record, boundary, projection });
            }
        }
        let saved_scale = self.pattern_scale;
        let saved_frozen = std::mem::replace(&mut self.viewport_frozen, frozen);
        let saved_visual = self.visual.clone();
        self.visual = if !viewport.visual_style_handle.is_null() {
            visual_style::resolve(
                self.doc,
                &visual_style::VisualStyleRequest::Object(viewport.visual_style_handle),
            )
        } else {
            visual_style::resolve(
                self.doc,
                &visual_style::VisualStyleRequest::RenderMode(viewport.render_mode),
            )
        };
        if let Some(linetypes) = self.linetypes {
            self.visual.linetypes = linetypes;
        }
        self.scene.visual_style = self.visual.clone();
        self.pattern_scale = if self.paper_pattern_scale {
            1.0
        } else {
            scale.abs()
        };
        let stroke_from = self.scene.strokes.len();
        let fill_from = self.scene.fills.len();
        let glyph_from = self.scene.glyphs.len();
        let picture_from = self.scene.pictures.len();
        let cut_from = self.cut_mark();
        let budget_before = self.budget.clone();
        let mut low = Vector2::new(f64::INFINITY, f64::INFINITY);
        let mut high = Vector2::new(f64::NEG_INFINITY, f64::NEG_INFINITY);
        for point in &clip {
            low = Vector2::new(low.x.min(point.x), low.y.min(point.y));
            high = Vector2::new(high.x.max(point.x), high.y.max(point.y));
        }
        // Ink a plot keeps may belong to a stroke whose middle lies outside.
        let overhang = self.sheet_walk.as_ref().filter(|state| state.options.keep_overhang && custom.is_some())
            .map(|_| self.scene.sheet_units_per_mm);
        if let Some(unit) = overhang {
            let reach = MAX_LINEWEIGHT_MM * 0.5 * unit;
            low = Vector2::new(low.x - reach, low.y - reach);
            high = Vector2::new(high.x + reach, high.y + reach);
        }
        let saved_cull = self.viewport_cull.take();
        let saved_window = self.active_window.take();
        if self.sheet_walk.is_none() && self.model_viewports > 0 && low.x <= high.x && low.y <= high.y {
            if let Some(bounds) = self.measure_model_bounds() {
                self.viewport_cull = Some(ViewportCull {
                    bounds,
                    axes: [Vector3::UNIT_X, Vector3::UNIT_Y, Vector3::UNIT_Z]
                        .map(|axis| to_paper.apply_rotation(axis)),
                    to_paper,
                    low,
                    high,
                });
            }
        }
        // A plot leaves out a line along the edge of a window.
        let window = Bounds { low, high };
        let saved_size = self.number_size;
        self.number_size = saved_size.max(window.size()).max(transform_size(&to_paper).1);
        let edge_lines = self.skip_non_plot_layers.then(|| EdgeLines::new(false, self.number_size));
        self.active_window = Some(window.grown(edge_lines.map_or(0.0, |lines| lines.within)));
        let saved_annotation = std::mem::replace(
            &mut self.annotation,
            super::annotation::AnnotationView::of(self.doc, viewport),
        );
        let saved_viewport = self.current_viewport.replace(viewport.common.handle);
        // Model space starts outside any insert, whatever holds the viewport.
        let saved_block_scale = std::mem::replace(&mut self.block_scale, 1.0);
        let owner = self.replace_owner(None);
        let instances = self.sheet_walk.as_mut().map(|state| std::mem::take(&mut state.instances));
        let clips = sheet_boundary.and_then(|boundary| self.push_clip(boundary));
        let streamed_strokes = self.sheet_walk.is_some() && clip.len() >= 3;
        if streamed_strokes {
            self.stroke_cuts.push(StrokeCut { overhang, ..StrokeCut::new(&clip, ClipSense::KeepInside, edge_lines, true) });
        }
        let slab = DepthSlab::new(viewport, &to_paper, direction);
        if slab.is_none() && (viewport.status.front_clipping || viewport.status.back_clipping) {
            self.omit_at(entity, &source.insert_path, DiagnosticKind::ClipStandIn,
                || "viewport depth cannot be mapped".into());
        }
        let saved_depth = std::mem::replace(&mut self.depth_slab, slab);
        self.walk_block("*Model_Space", &Frame::model(), &to_paper, &[]);
        self.depth_slab = saved_depth;
        if streamed_strokes {
            self.stroke_cuts.pop();
        }
        self.restore_clips(clips);
        self.restore_instances(instances);
        self.replace_owner(owner);
        self.block_scale = saved_block_scale;
        self.current_viewport = saved_viewport;
        self.annotation = saved_annotation;
        self.model_viewports += 1;
        self.viewport_cull = saved_cull;
        self.active_window = saved_window;
        self.number_size = saved_size;
        self.pattern_scale = saved_scale;
        self.viewport_frozen = saved_frozen;
        self.visual = saved_visual;
        self.scene.visual_style = self.visual.clone();
        if let Some(slab) = slab {
            clip_stroke_depth(&mut self.scene.strokes, &self.patterns.elements, stroke_from, slab, self.curve_samples);
        }
        let planar_stroke_from = if streamed_strokes { self.scene.strokes.len() } else { stroke_from };
        clip_recent_geometry(
            &mut self.scene,
            &self.patterns.elements,
            planar_stroke_from,
            fill_from,
            glyph_from,
            picture_from,
            (ClipSense::KeepInside, &clip, edge_lines),
            self.curve_samples,
        );
        self.compact_cut_sources(cut_from);
        // The walk was counted unclipped, which bounds it; the sheet keeps
        // only the clipped picture, so charge that instead.
        if let (Some(budget), Some(before)) = (self.budget.as_mut(), budget_before) {
            if !budget.exceeded {
                *budget = before;
                let outlines = self.sheet_walk.as_ref().map_or(&[][..], |state| state.fills.as_slice());
                budget.spent(&self.scene, outlines);
            }
        }
        if let Some(rect) = border {
            self.emit_viewport_border(rect, center_z, entity, frame, transform, source);
        }
    }

    fn emit_viewport_border(
        &mut self,
        rect: Vec<Vector2>,
        z: f64,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let points: Vec<_> = rect.iter().chain(rect.first())
            .map(|point| transform.apply(Vector3::new(point.x, point.y, z)))
            .collect();
        // The border ranks after whatever the viewport drew.
        let from = self.order_mark();
        self.emit_dedicated(&points, entity, frame, source);
        if !self.measuring {
            self.order += 1;
            self.stamp_order(self.order, from, entity.common().handle);
        }
    }

    /// The object that cuts the viewport. One on a frozen layer cuts nothing:
    /// the viewport shows its whole box.
    fn viewport_outline(&self, viewport: &crate::entities::Viewport, frame: &Frame) -> Handle {
        let handle = viewport.clip_boundary_handle;
        let frozen = self.doc.get_entity(handle).is_some_and(|outline| {
            let (layer, row) = self.layer(outline.common(), frame);
            self.layer_omission(layer, row) == Some(LayerOmission::Frozen)
        });
        if frozen { Handle::NULL } else { handle }
    }

    fn boundary_polygon(&self, handle: Handle) -> Option<Vec<Vector2>> {
        if handle.is_null() {
            return None;
        }
        let entity = self.doc.get_entity(handle)?;
        let points = match entity {
            EntityType::LwPolyline(poly) => lwpolyline_points(poly),
            EntityType::Polyline2D(poly) => polyline2d_points(poly),
            EntityType::Circle(circle) => circle_points(circle),
            EntityType::Ellipse(ellipse) => ellipse_points(ellipse),
            EntityType::Polyline(poly) => {
                poly.vertices.iter().map(|vertex| vertex.location).collect()
            }
            _ => return None,
        };
        if points.len() < 3 {
            return None;
        }
        Some(
            points
                .into_iter()
                .map(|point| Vector2::new(point.x, point.y))
                .collect(),
        )
    }

    fn draw_view_border(
        &mut self,
        border: &crate::entities::ViewBorder,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let width = border.max[0] - border.min[0];
        let height = border.max[1] - border.min[1];
        if width.abs() <= 1e-9 && height.abs() <= 1e-9 {
            self.fallback(entity, frame, source);
            return;
        }
        let points = world(
            transform,
            vec![
                Vector3::new(border.min[0], border.min[1], 0.0),
                Vector3::new(border.max[0], border.min[1], 0.0),
                Vector3::new(border.max[0], border.max[1], 0.0),
                Vector3::new(border.min[0], border.max[1], 0.0),
                Vector3::new(border.min[0], border.min[1], 0.0),
            ],
        );
        self.emit_dedicated(&points, entity, frame, source);
    }

    fn draw_section_symbol(
        &mut self,
        symbol: &crate::entities::SectionSymbol,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let vertices = section_vertices(symbol);
        if vertices.len() < 2 {
            self.fallback(entity, frame, source);
            return;
        }
        let path = section_path(&vertices);
        if path.len() < 2 {
            self.fallback(entity, frame, source);
            return;
        }
        let style = self.doc.section_view_style.clone();
        let symbol_scale = if symbol.symbol_scale.abs() > 1e-9 {
            symbol.symbol_scale.abs()
        } else {
            1.0
        };
        let show_plane = style
            .as_ref()
            .map(|item| item.show_plane_line)
            .unwrap_or(true);
        let show_ends = style
            .as_ref()
            .map(|item| item.show_end_lines)
            .unwrap_or(true);
        let mut drew = false;
        if show_plane {
            let points = world(transform, path.clone());
            if vertices.iter().any(|vertex| vertex.bulge.abs() > 1e-10) {
                let curves: Vec<Curve> = section_curves(&vertices)
                    .into_iter()
                    .map(|curve| transform_curve(transform, curve))
                    .collect();
                self.emit_analytic(&curves, &points, entity, frame, source.clone());
            } else {
                self.emit_dedicated(&points, entity, frame, source.clone());
            }
            drew = true;
        } else if show_ends {
            let length = style
                .as_ref()
                .map(|item| (item.end_line_length + item.end_line_overshoot).abs())
                .unwrap_or(0.0)
                * symbol_scale;
            for stub in [
                take_length(&path, length, false),
                take_length(&path, length, true),
            ] {
                if stub.len() >= 2 {
                    let points = world(transform, stub);
                    self.emit_dedicated(&points, entity, frame, source.clone());
                    drew = true;
                }
            }
        }
        if style.as_ref().is_some_and(|item| item.show_arrows) {
            let size = style
                .as_ref()
                .map(|item| item.arrow_size.abs())
                .unwrap_or(0.0)
                .max(1e-6)
                * symbol_scale;
            if let Some(direction) = path_side(&path, false) {
                let triangle = arrow_triangle(path[0], direction, size);
                self.emit_fill(
                    &world(transform, triangle),
                    entity,
                    frame,
                    source.clone(),
                    false,
                );
                drew = true;
            }
            if let Some(direction) = path_side(&path, true) {
                let origin = *path.last().unwrap();
                let triangle = arrow_triangle(origin, direction, size);
                self.emit_fill(
                    &world(transform, triangle),
                    entity,
                    frame,
                    source.clone(),
                    false,
                );
                drew = true;
            }
        }
        let label_height = style
            .as_ref()
            .map(|item| item.label_height)
            .filter(|height| *height > 1e-9)
            .unwrap_or(2.5)
            * symbol_scale;
        for vertex in &vertices {
            if vertex.label.is_empty() {
                continue;
            }
            let anchor = vertex.point + vertex.label_offset;
            self.draw_label(
                &super::text_draw::GlyphLabel {
                    text: &vertex.label,
                    shape_number: None,
                    insertion: anchor,
                    alignment: anchor,
                    use_alignment: false,
                    height: label_height,
                    rotation: 0.0,
                    width_factor: 1.0,
                    oblique: 0.0,
                    horizontal: 0,
                    vertical: 0,
                    normal: Vector3::UNIT_Z,
                    backward: false,
                    upside_down: false,
                    lines: &[],
                },
                "Standard",
                entity,
                frame,
                transform,
                source.clone(),
            );
            drew = true;
        }
        if !drew {
            self.fallback(entity, frame, source);
        }
    }

    fn draw_section_object(
        &mut self,
        data: &crate::entities::SectionObjectData,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let mut chains = Vec::new();
        if let Some(chain) = closed_chain(&data.vertices) {
            chains.push(chain);
        }
        if let Some(chain) = closed_chain(&data.back_line_vertices) {
            chains.push(chain);
        }
        let count = data.vertices.len().min(data.back_line_vertices.len());
        for index in 0..count {
            chains.push(vec![data.vertices[index], data.back_line_vertices[index]]);
        }
        if chains.is_empty() {
            self.fallback(entity, frame, source);
            return;
        }
        for chain in chains {
            self.emit_dedicated(&world(transform, chain), entity, frame, source.clone());
        }
    }

    fn draw_insert(
        &mut self,
        insert: &Insert,
        frame: &Frame,
        transform: &Transform,
        path: &[Handle],
    ) {
        if self.block_depth_spent(insert.common.handle, path, "Insert") {
            return;
        }
        let insert_doc = self.doc;
        let Some(record) = insert_doc.block_records.get(&insert.block_name) else {
            self.omit(
                EntityRef { handle: insert.common.handle, insert_path: path.into() },
                "Insert", DiagnosticKind::Empty, || format!("block {} is missing", insert.block_name),
            );
            return;
        };
        // Found here, in the insert's own drawing: its layer is not one of an xref's.
        let child = Frame::from_insert(self.look(), frame, &insert.common);
        if self.sheet_walk.is_some() && record.flags.is_xref_unloaded {
            self.diagnostic(insert.common.handle, "Insert", DiagnosticKind::XrefUnloaded);
            return;
        }
        let bound = self.sheet_walk.is_some();
        let unresolved = if bound {
            record.is_external_reference() && record.entity_handles.is_empty()
        } else {
            is_unresolved_xref(record)
        };
        if unresolved {
            if bound {
                self.draw_bound_xref(insert, record, &child, transform, path);
                return;
            }
            let link = match self.doc_id {
                DocId::Legacy(parent) => self.xrefs.link(parent, &insert.block_name),
                DocId::Bound(_) => None,
            };
            let reason = match link {
                Some(XrefLink::Loaded(id)) => {
                    self.draw_xref(insert, (DocId::Legacy(*id), self.xrefs.doc(*id)), None, &child, transform, path);
                    return;
                }
                Some(XrefLink::Failed(reason)) => reason.clone(),
                None => "unresolved xref".to_string(),
            };
            self.scene.skipped.push(SkippedEntity {
                kind: "Insert".to_string(),
                reason,
                source: EntityRef {
                    handle: insert.common.handle,
                    insert_path: path.into(),
                },
            });
            return;
        }
        let Some(cells) = self.insert_cells(insert, path) else { return; };
        let base = Transform::from_translation(record.base_point * -1.0);
        if !self.draw_block_cells((self.doc_id, insert_doc), insert, record, None, &base, &child, transform, path, cells) {
            return;
        }
        if bound || insert.attributes.is_empty() {
            return;
        }
        let insert_id = self.record_id(insert.common.handle);
        let block_id = self.record_id(record.handle);
        let previous = self.push_instance(InstanceStep {
            insert: insert_id,
            block: block_id,
            kind: InstanceKind::Block,
            cell: ArrayCell { row: 0, column: 0 },
        });
        self.draw_insert_attributes(insert, &child, transform, path, insert_id);
        self.restore_instances(previous);
    }

    fn draw_insert_attributes(
        &mut self, insert: &Insert, child: &Frame, transform: &Transform, path: &[Handle], insert_id: RecordId,
    ) {
        let owner = self.replace_owner(Some(insert_id));
        for attribute in &insert.attributes {
            let attribute = EntityType::AttributeEntity(Box::new(attribute.clone()));
            self.draw(&attribute, child, transform, path);
        }
        self.replace_owner(owner);
    }

    fn draw_bound_xref(
        &mut self,
        insert: &Insert,
        block: &crate::tables::BlockRecord,
        child: &Frame,
        transform: &Transform,
        path: &[Handle],
    ) {
        let record = self.record_id(block.handle);
        let state = self.sheet_walk.as_mut().expect("record-bound compilation");
        if state.ancestors.len() > 1 && block.flags.is_xref_overlay {
            self.diagnostic(insert.common.handle, "Insert", DiagnosticKind::XrefOverlay);
            return;
        }
        let resources = state.options.resources;
        let missing = DiagnosticKind::MissingResource { kind: ResourceKind::Xref, record };
        let Some((resources, id)) = resources.and_then(|r| r.xref(record).map(|id| (r, id))) else {
            self.diagnostic(insert.common.handle, "Insert", missing);
            return;
        };
        if state.ancestors.contains(&id) {
            self.diagnostic(insert.common.handle, "Insert", DiagnosticKind::XrefCycle);
            return;
        }
        let limits = state.options.xref_limits;
        let depth_exceeded = state.ancestors.len() > limits.max_depth;
        let drawings_exceeded = state.loaded.len() >= limits.max_drawings && !state.loaded.contains(&id);
        if depth_exceeded || drawings_exceeded {
            if !state.loaded.contains(&id) && resources.drawing(id).is_none() {
                self.diagnostic(insert.common.handle, "Insert", missing);
                return;
            }
            if !self.measuring {
                state.limit = Some(if depth_exceeded {
                    CompileLimit::XrefDepth { record, limit: limits.max_depth }
                } else {
                    CompileLimit::XrefDrawings { record, limit: limits.max_drawings }
                });
            }
            return;
        }
        let doc = match self.bound_drawings.get(id, resources) {
            Ok(doc) => doc,
            Err(failure) => {
                let kind = match failure {
                    BoundFailure::Missing => missing,
                    BoundFailure::Unreadable => DiagnosticKind::UnreadableResource { kind: ResourceKind::Xref, record },
                };
                self.diagnostic(insert.common.handle, "Insert", kind);
                return;
            }
        };
        let state = self.sheet_walk.as_mut().expect("record-bound compilation");
        state.loaded.insert(id);
        state.ancestors.push(id);
        let layers = self.attachment_layers.entry(record).or_insert_with(|| {
            std::sync::Arc::new(AttachmentLayers::new(self.root_doc, doc, &block.name))
        });
        self.attachments.push(AttachmentScope { doc, layers: std::sync::Arc::clone(layers) });
        self.draw_xref(insert, (DocId::Bound(id), doc), Some(record), child, transform, path);
        self.attachments.pop();
        self.sheet_walk.as_mut().expect("record-bound compilation").ancestors.pop();
    }

    /// An insert of an xref drawn with the model space of drawing `id` of
    /// [`Self::xrefs`], whose insertion base (`INSBASE`) sits at the insert.
    fn draw_xref(
        &mut self,
        insert: &Insert,
        (id, doc): (DocId, &'doc CadDocument),
        binding: Option<RecordId>,
        child: &Frame,
        transform: &Transform,
        path: &[Handle],
    ) {
        let Some(cells) = self.insert_cells(insert, path) else { return; };
        let insert_doc = (self.doc_id, self.doc);
        let saved = self.enter_doc(id, doc);
        if let Some(record) = doc.block_records.get("*Model_Space") {
            let base = Transform::from_translation(doc.header.model_space_insertion_base * -1.0);
            self.draw_block_cells(insert_doc, insert, record, binding, &base, child, transform, path, cells);
        } else {
            self.leave_doc(saved);
            self.omit(
                EntityRef { handle: insert.common.handle, insert_path: path.into() },
                "Insert", DiagnosticKind::Empty, || "xref drawing has no model space".into(),
            );
            return;
        }
        self.leave_doc(saved);
    }

    fn block_depth_spent(&mut self, handle: Handle, path: &[Handle], kind: &'static str) -> bool {
        const MAX_BLOCK_DEPTH: usize = 64;
        if self.block_depth < MAX_BLOCK_DEPTH {
            return false;
        }
        let record = self.record_id(handle);
        if let Some(state) = &mut self.sheet_walk {
            if !self.measuring && state.limit.is_none() {
                state.limit = Some(CompileLimit::BlockDepth { record, limit: MAX_BLOCK_DEPTH });
            }
        } else {
            self.omit(EntityRef { handle, insert_path: path.into() }, kind,
                DiagnosticKind::Unsupported, || "block nesting is too deep".into());
        }
        true
    }

    fn insert_cells(&mut self, insert: &Insert, path: &[Handle]) -> Option<Vec<Transform>> {
        let cells = cell_transforms(insert);
        if cells.is_empty() {
            self.omit(
                EntityRef { handle: insert.common.handle, insert_path: path.into() },
                "Insert", DiagnosticKind::Unsupported, || "insert array is too large".into(),
            );
            None
        } else {
            Some(cells)
        }
    }

    /// The block of `insert`, `record`, drawn at each cell of the insert's
    /// array and clipped by the insert's clip boundary. The insert is in
    /// `insert_doc`, the block in [`Self::doc`]: they differ for an xref. `child` is
    /// the look the insert hands down.
    /// `false` when the block is not drawn because it closes a cycle.
    #[expect(clippy::too_many_arguments, reason = "the insert, its block and the walk state it is drawn in")]
    fn draw_block_cells(
        &mut self,
        (insert_doc_id, insert_doc): (DocId, &'doc CadDocument),
        insert: &Insert,
        record: &crate::tables::BlockRecord,
        binding: Option<RecordId>,
        base: &Transform,
        child: &Frame,
        transform: &Transform,
        path: &[Handle],
        cells: Vec<Transform>,
    ) -> bool {
        let key = record.name.to_ascii_lowercase();
        if self.stack.contains(&key) {
            self.omit(
                EntityRef { handle: insert.common.handle, insert_path: path.into() },
                "Insert", DiagnosticKind::NotShown, || "block cycle".into(),
            );
            return false;
        }
        let mut child_path = path.to_vec();
        let generated_insert = self.sheet_walk.as_ref().is_some_and(|state| state.generated);
        if !generated_insert {
            child_path.push(insert.common.handle);
        }
        self.stack.insert(key.clone());
        self.block_depth += 1;
        let handles = self.ordered_handles(record);
        let saved_block_scale = self.block_scale;
        // A plot keeps the dashes of a scaled block as long as its linetype
        // says.
        if !self.skip_non_plot_layers {
            self.block_scale *= insert_block_scale(insert);
        }
        let block = binding.unwrap_or_else(|| self.record_id(record.handle));
        let insert_id = RecordId { drawing: block.drawing, handle: insert.common.handle };
        let kind = match (binding, self.doc_id) {
            (Some(_), DocId::Bound(drawing)) => InstanceKind::Xref { drawing },
            _ => InstanceKind::Block,
        };
        let columns = u32::from(insert.column_count.max(1));
        for (index, cell) in cells.into_iter().enumerate() {
            if self.text_halted {
                break;
            }
            let index = index as u32;
            let previous = if generated_insert {
                None
            } else {
                self.push_instance(InstanceStep {
                    insert: insert_id,
                    block,
                    kind,
                    cell: ArrayCell { row: index / columns, column: index % columns },
                })
            };
            let to_world = base.then(&cell).then(transform);
            let filter = if generated_insert {
                None
            } else {
                spatial_filter(insert_doc, insert).filter(|filter| filter.display_enabled)
            };
            let saved_size = self.number_size;
            let (scale, offset) = transform_size(transform);
            let at = insert.insert_point;
            self.number_size = saved_size.max(transform_size(&to_world).1).max(offset)
                .max(scale * at.x.abs().max(at.y.abs()));
            let boundary = filter.and_then(|filter| {
                let (mapping, size) = clip_to_world(filter, &to_world)?;
                self.number_size = self.number_size.max(size);
                if self.sheet_walk.is_some() && !self.measuring {
                    if let Some(inverted) = insert_doc.inverted_clip(filter.handle) {
                        if let Some(hole) = clip_polygon_world(&inverted.boundary, &mapping) {
                            return Some((ClipSense::KeepOutside, hole));
                        }
                    }
                }
                clip_polygon_world(&filter.boundary_points, &mapping).map(|ring| (ClipSense::KeepInside, ring))
            });
            let terms = boundary.as_ref().map(|(sense, ring)| (*sense, ring.as_slice()));
            // In a plot a line along the edge of a clip stays where the clip
            // is stored as two corners, and goes at one stored as a polygon,
            // be it a rectangle, or turned inside out.
            let ring_bounds = terms.map(|(_, ring)| Bounds::from_points(ring.iter().copied()));
            self.number_size = ring_bounds.map_or(self.number_size, |bounds| bounds.size().max(self.number_size));
            let edge_lines = self.skip_non_plot_layers.then(|| EdgeLines::new(
                matches!(terms, Some((ClipSense::KeepInside, _))) && filter.is_some_and(|filter| filter.boundary_points.len() == 2),
                self.number_size,
            ));
            if filter.is_some() && terms.is_none() && !self.measuring {
                if let Some(mut source) = self.provenance(insert.common.handle) {
                    source.object = insert_id;
                    source.record = Some(insert_id);
                    let state = self.sheet_walk.as_mut().unwrap();
                    state.diagnostics.push(Diagnostic { source, entity_kind: "Insert", kind: DiagnosticKind::ClipStandIn });
                }
            }
            let previous_window = self.active_window;
            if let (Some((ClipSense::KeepInside, _)), Some(bounds)) = (terms, ring_bounds) {
                let bounds = bounds.grown(edge_lines.map_or(0.0, |lines| lines.within));
                if previous_window.is_some_and(|window| !window.overlaps(bounds)) {
                    self.restore_instances(previous);
                    self.number_size = saved_size;
                    continue;
                }
                self.active_window = Some(previous_window.map_or(bounds, |window| window.intersect(bounds)));
            }
            let clips = if self.sheet_walk.is_some() && !self.measuring {
                terms.map(|(sense, ring)| ClipBoundary {
                    source: ClipSource::Insert(insert_id),
                    sense,
                    polygon: std::sync::Arc::from(ring),
                }).and_then(|boundary| self.push_clip(boundary))
            } else {
                None
            };
            let stroke_from = self.scene.strokes.len();
            let fill_from = self.scene.fills.len();
            let glyph_from = self.scene.glyphs.len();
            let picture_from = self.scene.pictures.len();
            let cut_from = self.cut_mark();
            let streamed_strokes = if let Some((sense, ring)) = terms.filter(|_| self.sheet_walk.is_some() && !self.measuring) {
                self.stroke_cuts.push(StrokeCut::new(ring, sense, edge_lines, true));
                true
            } else {
                false
            };
            if generated_insert {
                self.sheet_walk.as_mut().expect("generated insert has sheet state").generated = false;
            }
            for handle in &handles {
                if self.text_halted {
                    break;
                }
                if path.is_empty() && self.child_outside_viewport(insert.common.handle, *handle) && !(self.annotation.is_some() && self.holds_annotative(*handle)) {
                    continue;
                }
                let Some(entity) = self.doc.get_entity(*handle) else {
                    continue;
                };
                self.draw(entity, child, &to_world, &child_path);
            }
            if self.sheet_walk.is_some() && index == 0 && !insert.attributes.is_empty() {
                // Attributes are already positioned in the insert's parent
                // space and resolve their records and styles in that drawing.
                if binding.is_some() {
                    let attachment = self.attachments.pop();
                    let saved = self.enter_doc(insert_doc_id, insert_doc);
                    self.draw_insert_attributes(insert, child, transform, path, insert_id);
                    self.leave_doc(saved);
                    self.attachments.extend(attachment);
                } else {
                    self.draw_insert_attributes(insert, child, transform, path, insert_id);
                }
            }
            if generated_insert {
                self.sheet_walk.as_mut().expect("generated insert has sheet state").generated = true;
            }
            self.restore_clips(clips);
            self.active_window = previous_window;
            self.number_size = saved_size;
            if streamed_strokes {
                self.stroke_cuts.pop();
            }
            if let Some((sense, ring)) = terms {
                let planar_stroke_from = if streamed_strokes { self.scene.strokes.len() } else { stroke_from };
                clip_recent_geometry(
                    &mut self.scene,
                    &self.patterns.elements,
                    planar_stroke_from,
                    fill_from,
                    glyph_from,
                    picture_from,
                    (sense, ring, edge_lines),
                    self.curve_samples,
                );
                self.compact_cut_sources(cut_from);
            }
            self.restore_instances(previous);
            // `compile` cuts an inverted clip by its stored ring, whose slit
            // is no outline.
            let outlined = self.skip_non_plot_layers && self.look().header().xclip_frame == 1
                && (self.sheet_walk.is_some() || filter.is_some_and(|filter| insert_doc.inverted_clip(filter.handle).is_none()));
            if let Some((_, ring)) = terms.filter(|_| outlined) {
                // The outline is on the layer of the insert and has its paint.
                let common = crate::entities::EntityCommon {
                    color: crate::types::Color::ByBlock,
                    line_weight: crate::types::LineWeight::ByBlock,
                    ..Default::default()
                };
                let (layer, row) = self.layer(&common, child);
                if self.layer_omission(layer, row).is_some() {
                    continue;
                }
                let height = to_world.apply(Vector3::ZERO).z;
                let outline: Vec<_> = ring.iter().chain(ring.first())
                    .map(|point| Vector3::new(point.x, point.y, height)).collect();
                let style = self.styles.share(resolve_style(self.look(), &common, child, &self.visual, self.sheet, self.plot_weight_scale));
                let source = EntityRef { handle: insert.common.handle, insert_path: path.into() };
                // It takes the rank of the insert, and so lies under all that
                // the clip leaves.
                self.emit_plain(&outline, &[], style, source);
            }
        }
        self.block_scale = saved_block_scale;
        self.block_depth -= 1;
        self.stack.remove(&key);
        true
    }

    fn draw_label(
        &mut self,
        label: &super::text_draw::GlyphLabel<'_>,
        style_name: &str,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        self.draw_label_with_transforms(
            label, style_name, entity, frame, transform, transform, source,
        );
    }

    #[expect(clippy::too_many_arguments, reason = "the label, the entity it belongs to, and the frame and the two transforms it is drawn with")]
    fn draw_label_with_transforms(
        &mut self,
        label: &super::text_draw::GlyphLabel<'_>,
        style_name: &str,
        entity: &EntityType,
        frame: &Frame,
        anchor_transform: &Transform,
        glyph_transform: &Transform,
        source: EntityRef,
    ) {
        if label.shape_number.is_none() && self.defer_text() {
            if !label.text.trim().is_empty() {
                let (raw, stored) = match entity {
                    EntityType::Text(text) => (text.value.as_str(), true),
                    EntityType::AttributeEntity(attribute) => (attribute.value.as_str(), true),
                    EntityType::AttributeDefinition(_) => (label.text, true),
                    _ => (label.text, false),
                };
                let (content, placement) = super::deferred_text::single_line(raw, label, anchor_transform, glyph_transform);
                self.push_text(entity, frame, style_name, TextContentRef::SingleLine(content), placement, stored);
            }
            return;
        }
        let mut effective_label = self.effective_label(label, style_name);
        use_saved_baseline(&mut effective_label);
        let label = &effective_label;
        if self.look().header().quick_text_mode {
            let points = world(anchor_transform, super::text_draw::quick_box(label));
            let style = self.styles.share(resolve_style(
                self.look(),
                entity.common(),
                frame,
                &self.visual,
                self.sheet,
                self.plot_weight_scale,
            ));
            self.emit_plain(&points, &[], style, source);
            return;
        }
        let mut missing = Vec::new();
        let mut font_stand_in = false;
        let produced = match self.font_for(style_name) {
            None => None,
            Some(FaceFont::Shape { font, substituted }) => {
                font_stand_in = *substituted;
                let painted = super::text_draw::glyph_text(label.text, |ch| font.contains_number(ch as u16));
                let label = super::text_draw::GlyphLabel { text: &painted, ..*label };
                // A character the shape font has no shape for draws nothing
                // (CJK text under the stroke font that stands in for a
                // missing SHX/big font): reported below so a viewer can tell.
                if label.shape_number.is_none() {
                    missing.extend(label.text.chars().filter(|ch| {
                        !ch.is_whitespace()
                            && u16::try_from(u32::from(*ch))
                                .map_or(true, |number| !font.contains_number(number))
                    }));
                }
                Some(PreparedLabel::Strokes(super::text_draw::place_label(
                    font, &label,
                )))
            }
            Some(FaceFont::TrueType(font)) => Some(PreparedLabel::TrueType(font.clone())),
        };
        let Some(produced) = produced else {
            let record = self.record_id(super::style::text_style(self.doc, style_name).map_or(Handle::NULL, |style| style.handle));
            self.omit(source, kind_of(entity), DiagnosticKind::MissingResource { kind: ResourceKind::Font, record },
                || format!("font for style {style_name} was not found"));
            return;
        };
        if font_stand_in {
            self.diagnostic(source.handle, kind_of(entity), DiagnosticKind::FontStandIn);
        }
        self.report_missing_glyphs(entity, &source, missing);
        let mut style = resolve_style(self.look(), entity.common(), frame, &self.visual, self.sheet, self.plot_weight_scale);
        apply_face_color(&mut style, self.visual.face_color);
        let style = self.styles.share(style);
        match produced {
            PreparedLabel::Strokes(chains) => {
                for chain in chains {
                    self.emit_plain(
                        &world(anchor_transform, chain),
                        &[],
                        std::sync::Arc::clone(&style),
                        source.clone(),
                    );
                }
            }
            // A run without text shows nothing; a shape number has no
            // TrueType glyph either.
            PreparedLabel::TrueType(_) if label.text.is_empty() => {}
            PreparedLabel::TrueType(font) => {
                self.note_memory_font(&font);
                #[cfg(feature = "render")]
                let report_characters = self.sheet_walk.is_some() && !self.measuring;
                #[cfg(feature = "render")]
                let needs_face = report_characters || label.text.contains('\u{2205}');
                #[cfg(feature = "render")]
                let mut painted = std::borrow::Cow::Borrowed(label.text);
                #[cfg(not(feature = "render"))]
                let painted = std::borrow::Cow::Borrowed(label.text);
                #[cfg(feature = "render")]
                if let Some(face) = if needs_face { self.ttf_font(&font) } else { None } {
                    painted = super::text_draw::glyph_text(label.text, |ch| face.lookup_glyph_index(ch) != 0);
                    let missing = report_characters.then(|| painted.chars()
                        .filter(|&character| !character.is_whitespace() && face.lookup_glyph_index(character) == 0)
                        .collect());
                    if let Some(missing) = missing {
                        self.report_missing_glyphs(entity, &source, missing);
                    }
                }
                if !label.lines.is_empty() {
                    // The run's glyphs are rasterised later; its lines are
                    // strokes, measured with the advances the atlas uses.
                    #[cfg(feature = "render")]
                    let advances: Vec<f64> = self
                        .ttf_font(&font)
                        .map(|face| {
                            painted.chars()
                                .map(|ch| face.metrics(ch, 1.0).advance_width as f64)
                                .collect()
                        })
                        .unwrap_or_default();
                    #[cfg(not(feature = "render"))]
                    let advances: Vec<f64> = Vec::new();
                    for chain in super::text_draw::place_lines(label, &advances) {
                        self.emit_plain(
                            &world(anchor_transform, chain),
                            &[],
                            std::sync::Arc::clone(&style),
                            source.clone(),
                        );
                    }
                }
                let anchor = anchor_transform.apply(super::text_draw::anchor_of(label));
                let basis = Matrix3::arbitrary_axis(label.normal) * Matrix3::rotation_z(label.rotation);
                let local_x = basis * Vector3::UNIT_X;
                let local_y = basis * Vector3::UNIT_Y;
                let axis_x = glyph_transform.apply_rotation(local_x);
                let axis_y = glyph_transform.apply_rotation(local_y);
                let scale_x = axis_x.length().max(1e-9);
                let scale_y = axis_y.length().max(1e-9);
                if let Some(slab) = self.depth_slab {
                    let reach = super::sheet_text_ref::line_reach(&painted, label.height, label.width_factor, label.oblique, false);
                    match slab.text_plane(anchor, [axis_x, axis_y], reach) {
                        Cut::Keep => {}
                        Cut::Drop => return,
                        Cut::Crosses => self.substitution(source.clone(), kind_of(entity), DiagnosticKind::ClipStandIn),
                    }
                }
                self.scene.glyphs.push(super::scene::GlyphRun {
                    text: painted.into_owned(),
                    anchor,
                    rotation: 0.0,
                    height: label.height * scale_y,
                    width_factor: label.width_factor * scale_x / scale_y,
                    horizontal: label.horizontal,
                    vertical: label.vertical,
                    normal: {
                        let normal = axis_x.cross(&axis_y);
                        if normal.length_squared() > 1e-18 {
                            normal * (1.0 / normal.length())
                        } else {
                            Vector3::UNIT_Z
                        }
                    },
                    axis_x: axis_x * (1.0 / scale_x),
                    axis_y: axis_y * (1.0 / scale_y),
                    oblique: label.oblique,
                    backward: label.backward,
                    upside_down: label.upside_down,
                    font: font.name.clone(),
                    font_path: font.path.clone(),
                    rgb: style.rgb,
                    aci7: style.aci7,
                    aci: style.aci,
                    opacity: style.opacity,
                    source,
                    order: 0,
                });
            }
        }
    }

    fn report_missing_glyphs(&mut self, entity: &EntityType, source: &EntityRef, missing: Vec<char>) {
        if missing.is_empty() {
            return;
        }
        let kind = kind_of(entity);
        if self.sheet_walk.is_some() {
            for character in missing {
                self.diagnostic(source.handle, kind, DiagnosticKind::MissingGlyph(character));
            }
        } else {
            if !self.scene.fallbacks.last().is_some_and(|entry| entry.source == *source) {
                self.scene.fallbacks.push(FallbackEntry { kind: kind.into(), source: source.clone() });
            }
        }
    }

    fn effective_label<'a>(
        &self,
        label: &super::text_draw::GlyphLabel<'a>,
        style_name: &str,
    ) -> super::text_draw::GlyphLabel<'a> {
        let width_factor = super::text_draw::effective_width(label.width_factor);
        let Some(style) = super::style::text_style(self.style_owner(), style_name) else {
            return super::text_draw::GlyphLabel { width_factor, ..*label };
        };
        super::text_draw::GlyphLabel {
            text: label.text,
            shape_number: label.shape_number,
            insertion: label.insertion,
            alignment: label.alignment,
            use_alignment: label.use_alignment,
            height: label.height,
            rotation: label.rotation,
            width_factor,
            oblique: label.oblique + style.oblique_angle,
            horizontal: label.horizontal,
            vertical: label.vertical,
            normal: label.normal,
            backward: label.backward || style.flags.backward,
            upside_down: label.upside_down || style.flags.upside_down,
            lines: label.lines,
        }
    }

    #[cfg(feature = "render")]
    fn ttf_font(&mut self, font: &TtfRef) -> Option<&fontdue::Font> {
        let key = font.cache_key();
        if !self.ttf_fonts.contains_key(&key) {
            let parse = |bytes: &[u8]| fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()).ok();
            let parsed = if font.path.as_os_str().is_empty() {
                self.memory_ttf(&font.name).and_then(|(_, bytes)| parse(bytes))
            } else {
                std::fs::read(&font.path).ok().and_then(|bytes| parse(&bytes))
            };
            self.ttf_fonts.insert(key.clone(), parsed);
        }
        let font = self.ttf_fonts.get(&key)?;
        font.as_ref()
    }

    /// A TrueType, collection or OpenType file from `font_files`, matched
    /// case-insensitively on the file name, or on the stem when `requested`
    /// has no extension (a typeface name such as `Arial`).
    fn memory_ttf(&self, requested: &str) -> Option<(String, &[u8])> {
        let wanted = lower_file_name(requested);
        let has_extension = std::path::Path::new(&wanted).extension().is_some();
        self.font_files.iter().find_map(|(name, bytes)| {
            let file = lower_file_name(name);
            if !is_ttf_name(&file) {
                return None;
            }
            let matches = file == wanted
                || (!has_extension
                    && std::path::Path::new(&file)
                        .file_stem()
                        .is_some_and(|stem| stem.to_string_lossy() == wanted));
            matches.then_some((file, bytes.as_slice()))
        })
    }

    /// Record the bytes of an in-memory font that glyph runs rely on.
    fn note_memory_font(&mut self, font: &TtfRef) {
        if !font.path.as_os_str().is_empty()
            || self.scene.fonts.iter().any(|(name, _)| *name == font.name)
        {
            return;
        }
        let shared = self
            .memory_ttf(&font.name)
            .map(|(name, bytes)| (name, std::sync::Arc::<[u8]>::from(bytes)));
        if let Some(shared) = shared {
            self.scene.fonts.push(shared);
        }
    }

    fn font_for(&mut self, style_name: &str) -> Option<&FaceFont> {
        let doc = self.style_owner();
        if !std::ptr::eq(doc, self.doc) {
            let key = std::ptr::from_ref(doc);
            if !self.foreign_mark_fonts.get(&key).is_some_and(|fonts| fonts.contains_key(style_name)) {
                let font = self.load_font(doc, style_name);
                self.foreign_mark_fonts.entry(key).or_default().insert(style_name.to_string(), font);
            }
            return self.foreign_mark_fonts.get(&key)?.get(style_name)?.as_ref();
        }
        if !self.fonts.contains_key(style_name) {
            let loaded = self.load_font(doc, style_name);
            self.fonts.insert(style_name.to_string(), loaded);
        }
        self.fonts.get(style_name)?.as_ref()
    }

    fn load_font(&mut self, doc: &CadDocument, style_name: &str) -> Option<FaceFont> {
        let style = super::style::text_style(doc, style_name);
        let shape_file = style.is_some_and(|style| style.is_shape_file);
        if let Some(style) = style {
            if let Some(font) = self.load_style_font(style) {
                return Some(font);
            }
            for name in [&style.font_file, &style.true_type_font] {
                if name.is_empty() {
                    continue;
                }
                let name = lower_file_name(name);
                if !self.scene.missing_fonts.contains(&name) {
                    self.scene.missing_fonts.push(name);
                }
            }
        }
        // A missing shape style must not borrow the stroke font: its numbers
        // mean something else there.
        if shape_file || (style.is_none() && style_name.starts_with('\u{0}')) {
            None
        } else {
            Some(FaceFont::Shape { font: super::stroke_font::font(), substituted: true })
        }
    }

    fn load_style_font(&self, style: &crate::tables::TextStyle) -> Option<FaceFont> {
        let mut names = Vec::new();
        if !style.font_file.is_empty() {
            names.push(style.font_file.clone());
        }
        if !style.true_type_font.is_empty() {
            names.push(style.true_type_font.clone());
        }
        if !style.big_font_file.is_empty() {
            names.push(style.big_font_file.clone());
        }
        let prefer_ttf = style.font_file.to_ascii_lowercase().ends_with(".ttf");
        if !prefer_ttf {
            for name in &names {
                if let Some(bytes) = self.font_data(name) {
                    if let Some(font) = super::shx::ShapeFont::load_bytes(bytes) {
                        return Some(FaceFont::Shape { font, substituted: false });
                    }
                }
                if let Some(path) = self.find_font_on_disk(name, &["shp", "shx", ""]) {
                    if let Some(font) = super::shx::ShapeFont::load(&path) {
                        return Some(FaceFont::Shape { font, substituted: false });
                    }
                }
            }
        }
        for name in &names {
            if let Some((file, _)) = self.memory_ttf(name) {
                return Some(FaceFont::TrueType(TtfRef {
                    name: file,
                    path: std::path::PathBuf::new(),
                }));
            }
            if let Some(path) = self.find_font_on_disk(name, &["ttf", ""]) {
                if is_ttf_name(&path.to_string_lossy()) || is_ttf_name(name) {
                    return Some(FaceFont::TrueType(TtfRef {
                        name: lower_file_name(&path.to_string_lossy()),
                        path,
                    }));
                }
            }
        }
        None
    }

    fn find_font_on_disk(&self, name: &str, extensions: &[&str]) -> Option<std::path::PathBuf> {
        if self.sheet_walk.is_some() {
            return None;
        }
        find_font_file(self.font_dirs, name, extensions)
    }

    fn font_data(&self, requested: &str) -> Option<&[u8]> {
        let requested = std::path::Path::new(requested);
        let requested_file = requested
            .file_name()
            .map(|file| file.to_string_lossy().into_owned())
            .unwrap_or_else(|| requested.to_string_lossy().into_owned());
        let requested_stem = requested
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| requested_file.clone());
        self.font_files.iter().find_map(|(name, bytes)| {
            let path = std::path::Path::new(name);
            let file = path.file_name()?.to_string_lossy();
            let stem = path
                .file_stem()
                .map(|stem| stem.to_string_lossy())
                .unwrap_or_else(|| file.clone());
            (file.eq_ignore_ascii_case(&requested_file)
                || stem.eq_ignore_ascii_case(&requested_stem))
            .then_some(bytes.as_slice())
        })
    }

    /// A copy of `table` that flows bottom to top, when its table style says
    /// so and the table carries no flow direction of its own; `None` when the
    /// table draws as it is (the explode cannot see the style).
    fn table_with_style_flow(
        &self,
        table: &crate::entities::Table,
    ) -> Option<crate::entities::Table> {
        if table.own_flow_direction().is_some() {
            return None;
        }
        match self.doc.objects.get(&table.table_style_handle?)? {
            crate::objects::ObjectType::TableStyle(style)
                if style.flow_direction == crate::objects::TableFlowDirection::Up =>
            {
                let mut up = table.clone();
                up.legacy_style_override
                    .get_or_insert_with(Default::default)
                    .flow_direction = Some(1);
                Some(up)
            }
            _ => None,
        }
    }

    /// A multileader as it is shown rather than as EXPLODE leaves it: filled arrowheads and the landing,
    /// with an insert for its block content and for each arrowhead that is a block.
    fn multileader_parts(&mut self, leader: &crate::entities::MultiLeader) -> Vec<EntityType> {
        let mut parts = self.doc.flatten_multileader_with_context(leader);
        if leader.path_type == crate::entities::MultiLeaderPathType::Invisible {
            return parts;
        }
        if leader.extend_leader_to_text {
            let extensions = self.leader_extensions(leader, &parts);
            parts.extend(extensions);
        }
        parts
    }

    /// "Extend leader to text": the landing runs on past its own length to the
    /// end of the line of text it is attached to, a landing gap short of it,
    /// where that line stops short of the text's box.
    fn leader_extensions(&mut self, leader: &crate::entities::MultiLeader, parts: &[EntityType]) -> Vec<EntityType> {
        use crate::entities::modification::explode as ex;
        use crate::entities::TextAttachmentType as At;
        let Some(mtext) = parts.iter().find_map(|part| match part {
            EntityType::MText(mtext) => Some(mtext),
            _ => None,
        }) else {
            return Vec::new();
        };
        if !leader.enable_dogleg {
            return Vec::new();
        }
        let mut laid = crate::entities::modification::explode::explode_mtext_for_display(mtext);
        self.layout_mtext_parts(mtext, &mut laid);
        let (u, v) = mtext_text_axes(mtext);
        // Each run: how far up the text it sits, and where it starts and ends along it.
        let mut runs: Vec<(f64, f64, f64)> = Vec::new();
        for part in &laid {
            let EntityType::Text(text) = part else {
                continue;
            };
            let mut ink = text.clone();
            ink.value = ink.value.trim_end().to_string();
            if ink.value.is_empty() {
                continue;
            }
            let face = self.cap_ratio(&ink.style);
            let start = ink.insertion_point.dot(&u);
            runs.push((ink.insertion_point.dot(&v), start, start + self.text_advance(&ink) / face));
        }
        let top = runs.iter().map(|r| r.0).fold(f64::NEG_INFINITY, f64::max);
        let bottom = runs.iter().map(|r| r.0).fold(f64::INFINITY, f64::min);
        let slack = 0.5 * mtext.height.abs();
        let context = &leader.context;
        let mut extensions = Vec::new();
        for root in &context.leader_roots {
            let length = root.direction.length();
            if length <= f64::EPSILON || root.landing_distance <= 0.0 {
                continue;
            }
            let direction = root.direction * (1.0 / length);
            // Negative where the landing runs back into the text, from its right.
            let along = direction.dot(&u);
            if along.abs() < 0.5 {
                continue;
            }
            let attached = if along < 0.0 { context.text_right_attachment } else { context.text_left_attachment };
            let line = match attached {
                At::TopOfTopLine
                | At::MiddleOfTopLine
                | At::BottomOfTopLineUnderlineBottomLine
                | At::BottomOfTopLineUnderlineTopLine
                | At::BottomOfTopLineUnderlineAll => top,
                At::MiddleOfBottomLine | At::BottomOfBottomLine | At::BottomLine => bottom,
                At::MiddleOfText | At::CenterOfText | At::CenterOfTextOverline => continue,
            };
            let on_line = runs.iter().filter(|r| (r.0 - line).abs() < slack);
            let edge = if along < 0.0 {
                on_line.map(|r| r.2).fold(f64::NEG_INFINITY, f64::max) + context.landing_gap
            } else {
                on_line.map(|r| r.1).fold(f64::INFINITY, f64::min) - context.landing_gap
            };
            let reach = (edge - root.connection_point.dot(&u)) / along;
            if reach.is_finite() && reach > root.landing_distance {
                let mut rule = crate::entities::Line::from_points(
                    root.connection_point + direction * root.landing_distance,
                    root.connection_point + direction * reach,
                );
                rule.common = ex::leader_common(leader, None);
                rule.common.handle = Handle::NULL;
                extensions.push(EntityType::Line(rule));
            }
        }
        extensions
    }

    fn draw_exploded(
        &mut self,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        path: &[Handle],
        source: EntityRef,
    ) {
        if self.defer_text() {
            if let EntityType::MText(mtext) = entity {
                self.push_paragraph(mtext, entity, frame, transform);
                return;
            }
        }
        if let EntityType::Dimension(dimension) = entity {
            if self.draw_dimension_block(dimension, frame, transform, path) {
                return;
            }
            if self.skip_non_plot_layers {
                self.diagnostic(source.handle, kind_of(entity), DiagnosticKind::GeometryStandIn);
            }
        }
        let mut parts = match entity {
            EntityType::Dimension(dimension) => {
                let doc = self.doc;
                let base = dimension.base();
                let style = doc
                    .dim_styles
                    .get(&base.style_name)
                    .map(|style| doc.dim_style_in_effect(style, &base.common.extended_data));
                let mut parts =
                    crate::entities::modification::explode::explode_dimension_measured(
                        dimension,
                        style.as_ref(),
                        &mut |mtext| self.mtext_ink_size(mtext),
                    );
                doc.name_linetypes(&mut parts, Some(&base.common));
                parts
            }
            EntityType::MultiLeader(leader) => self.multileader_parts(leader),
            EntityType::Leader(leader) => self.leader_parts(leader),
            EntityType::MText(mtext) => crate::entities::modification::explode::explode_mtext_for_display(mtext),
            _ => entity.explode(),
        };
        // A multileader's text is written in the style the multileader names, not the "Standard" explode leaves.
        if let EntityType::MultiLeader(leader) = entity {
            let style = leader
                .context
                .text_style_handle
                .or(leader.text_style_handle)
                .filter(|handle| !handle.is_null())
                .and_then(|handle| self.doc.text_styles.iter().find(|style| style.handle == handle))
                .map(|style| style.name.clone());
            if let Some(name) = style {
                for part in &mut parts {
                    if let EntityType::MText(mtext) = part {
                        mtext.style = name.clone();
                    }
                }
            }
        }
        // A multileader keeps its text's mask on itself, not on the text it shows.
        if let EntityType::MultiLeader(leader) = entity {
            let context = &leader.context;
            if context.background_fill_enabled || context.background_mask_fill_on {
                for part in &mut parts {
                    if let EntityType::MText(mtext) = part {
                        // 291 asks for the window colour, 292 says there is a fill.
                        mtext.background_fill_flags = if context.background_fill_enabled { 3 } else { 1 };
                        mtext.background_scale = context.background_scale_factor;
                        mtext.background_color = context.background_fill_color;
                    }
                }
            }
        }
        if let EntityType::MText(mtext) = entity {
            self.layout_mtext_parts(mtext, &mut parts);
            self.draw_mtext_background(mtext, &parts, entity, frame, transform, &source);
            if parts.is_empty() && mtext_is_blank(mtext) {
                // Nothing to draw, in AutoCAD either: no box in its place.
                self.omit(source, kind_of(entity), DiagnosticKind::Empty, || "MTEXT has no visible text".into());
                return;
            }
        }
        if parts.is_empty() {
            self.fallback(entity, frame, source);
            return;
        }
        // The parts are the entity's own picture: they draw under its handle,
        // so a viewer selects and tells apart the entity, not anonymous parts.
        let handle = entity.common().handle;
        for part in &mut parts {
            if part.common().handle.is_null() {
                part.common_mut().handle = handle;
            }
        }
        // Generated members belong to their parent but did not have their
        // own records. The legacy picture keeps the parent's rank.
        if self.sheet_walk.is_some() && !self.measuring {
            let owner_id = self.provenance(handle).map(|source| source.object);
            let owner = self.replace_owner(owner_id);
            let state = self.sheet_walk.as_mut().expect("sheet output");
            let generated = std::mem::replace(&mut state.generated, true);
            for part in &parts {
                self.draw(part, frame, transform, path);
            }
            self.sheet_walk.as_mut().expect("sheet output").generated = generated;
            self.replace_owner(owner);
        } else {
            for part in &parts {
                self.draw_inner(part, frame, transform, path);
            }
        }
    }

    fn leader_parts(&self, leader: &crate::entities::Leader) -> Vec<EntityType> {
        use crate::entities::modification::explode as ex;

        let Some(style) = self.doc.dim_styles.get(&leader.dimension_style) else {
            return ex::explode_leader_hooked(leader, ex::leader_hook_size(leader, None));
        };
        let overridden = style.with_overrides(&leader.common.extended_data);
        let style = overridden.as_ref().unwrap_or(style);
        let size = (style.dimasz * ex::dimension_scale(style)).abs();
        let arrow_size = if self.annotation_resolved { leader.arrow_size } else { size };
        let block = (!style.dimldrblk.is_null()).then(|| {
            self.doc.block_records.iter().find(|r| r.handle == style.dimldrblk)
        }).flatten();
        let arrow_enabled = leader.arrow_enabled
            && arrow_size > 0.0
            && !block.is_some_and(|r| r.name.eq_ignore_ascii_case("_NONE"));
        let creation_type = self.doc.written_annotation(leader);
        let sized;
        let leader = if arrow_enabled != leader.arrow_enabled
            || creation_type != leader.creation_type
            || (arrow_enabled && arrow_size != leader.arrow_size)
        {
            sized = crate::entities::Leader { arrow_size, arrow_enabled, creation_type, ..leader.clone() };
            &sized
        } else {
            leader
        };
        // Beside a text that stands above the line, the line goes on to the
        // far end of the text; a text centred on it starts after it.
        let under_text = self.skip_non_plot_layers.then(|| {
            if style.dimtad == 0 || leader.creation_type != crate::entities::LeaderCreationType::WithText {
                return 0.0;
            }
            let (scale, width) = if self.annotation_resolved && style.dimasz != 0.0 {
                (leader.arrow_size / style.dimasz, leader.text_width)
            } else {
                let width = match self.doc.get_entity(leader.annotation_handle) {
                    Some(EntityType::MText(text)) => text.extents_width,
                    _ => leader.text_width,
                };
                (ex::dimension_scale(style), width)
            };
            (style.dimgap * scale).abs() + width.max(0.0)
        });
        let mut parts = ex::explode_leader_for_display(leader, size, block.map(|record| record.name.as_str()), under_text);
        // ByBlock is the leader's own, in colour, weight and linetype.
        let color = Some(style.dimclrd_true_color.unwrap_or_else(|| crate::types::Color::from_index(style.dimclrd)))
            .filter(|color| *color != crate::types::Color::ByBlock);
        let weight = crate::types::LineWeight::from_value(style.dimlwd);
        for part in &mut parts {
            let common = part.common_mut();
            if let Some(color) = color {
                common.color = color;
                common.color_name = None;
                common.color_book_handle = None;
            }
            if weight != crate::types::LineWeight::ByBlock {
                common.line_weight = weight;
            }
            if !style.dimltex_handle.is_null() {
                common.linetype.clear();
                common.linetype_handle = Some(style.dimltex_handle);
            }
        }
        self.doc.name_linetypes(&mut parts, Some(&leader.common));
        parts
    }

    /// A table's anonymous `*T` block holds the picture as AutoCAD shows it:
    /// merged cells, borders, per-cell text height and alignment. Draw it, as
    /// for a DIMENSION. `false` when there is none (or it is empty), so the
    /// caller lays the table out from its cells.
    fn draw_table_block(
        &mut self,
        table: &crate::entities::Table,
        frame: &Frame,
        transform: &Transform,
        path: &[Handle],
    ) -> bool {
        let record = table
            .block_record_handle
            .and_then(|handle| self.doc.block_records.iter().find(|r| r.handle == handle))
            .or_else(|| self.doc.block_records.get(&table.block_name));
        let Some(record) = record else {
            return false;
        };
        if record.entity_handles.is_empty() || is_unresolved_xref(record) {
            return false;
        }
        let key = record.name.to_ascii_lowercase();
        if self.stack.contains(&key) {
            return false;
        }
        if self.block_depth_spent(table.common.handle, path, "Table") {
            return true;
        }
        // The block is saved already turned to the table's direction (a
        // table turned 90° stores block lines along +Y and MTEXT with
        // direction (0,1)), so it is only moved to the insertion point.
        let at = table.insertion_point;
        let placed = Transform::from_matrix(Matrix4 {
            m: [
                [1.0, 0.0, 0.0, at.x],
                [0.0, 1.0, 0.0, at.y],
                [0.0, 0.0, 1.0, at.z],
                [0.0, 0.0, 0.0, 1.0],
            ],
        })
        .then(transform);
        let child = Frame::from_insert(self.look(), frame, &table.common);
        let picture_owner = self.sheet_walk.as_ref().and_then(|state| state.owner)
            .unwrap_or_else(|| self.record_id(table.common.handle));
        let owner = self.replace_owner(Some(picture_owner));
        let mut child_path = path.to_vec();
        child_path.push(table.common.handle);
        self.walk_picture(record, key, &child, &placed, &child_path);
        self.replace_owner(owner);
        true
    }

    /// Draw AutoCAD's cached dimension picture when the DIMENSION references a
    /// non-empty anonymous block.  That block already contains the exact lines,
    /// arrow solids and text AutoCAD displays, including any custom arrowheads
    /// or text placement, so drawing it is the only way to match the editor
    /// one-to-one.  Returns `false` when the block is missing or empty so the
    /// caller can fall back to regenerating the geometry from the dimension.
    fn draw_dimension_block(
        &mut self,
        dimension: &crate::entities::Dimension,
        frame: &Frame,
        transform: &Transform,
        path: &[Handle],
    ) -> bool {
        let base = dimension.base();
        let block_name = &base.block_name;
        if block_name.is_empty() {
            return false;
        }
        let Some(record) = self.doc.block_records.get(block_name) else {
            return false;
        };
        if record.entity_handles.is_empty() {
            return false;
        }
        if is_unresolved_xref(record) {
            return false;
        }
        let key = block_name.to_ascii_lowercase();
        if self.stack.contains(&key) {
            return false;
        }
        if self.block_depth_spent(base.common.handle, path, "Dimension") {
            return true;
        }
        let child = Frame::from_insert(self.look(), frame, &base.common);
        let picture_owner = self.sheet_walk.as_ref().and_then(|state| state.owner)
            .unwrap_or_else(|| self.record_id(base.common.handle));
        let owner = self.replace_owner(Some(picture_owner));
        // Group 12 places the block (in the dimension's OCS); it is zero for a dimension
        // drawn in place, not for one inside a block definition (#1074).
        let offset = Matrix3::arbitrary_axis(base.normal) * base.insertion_point;
        let placed = Transform::from_matrix(Matrix4::translation(offset.x, offset.y, offset.z)).then(transform);
        let mut child_path = path.to_vec();
        child_path.push(base.common.handle);
        self.walk_picture(record, key, &child, &placed, &child_path);
        self.replace_owner(owner);
        true
    }

    fn walk_picture(
        &mut self, record: &crate::tables::BlockRecord, key: String,
        frame: &Frame, transform: &Transform, path: &[Handle],
    ) {
        let handles = self.ordered_handles(record);
        self.stack.insert(key.clone());
        self.block_depth += 1;
        for handle in &handles {
            if let Some(entity) = self.doc.get_entity(*handle) {
                self.draw(entity, frame, transform, path);
            }
        }
        self.block_depth -= 1;
        self.stack.remove(&key);
    }

    /// Sets the runs `explode` makes of an MTEXT one after another, as they measure. They come with their places in the
    /// object coordinates of its plane and leave with those in the drawing, which a label is drawn from.
    fn layout_mtext_parts(&mut self, mtext: &crate::entities::MText, parts: &mut [EntityType]) {
        let (x_axis, y_axis) = mtext_text_axes(mtext);
        let to_drawing = Matrix3::arbitrary_axis(mtext.normal);

        // A run after a tab keeps its stop (or goes past it, when the
        // measured text before it is longer than laid out).
        let tabs = crate::entities::modification::explode::mtext_tab_starts(mtext);
        let mut row_y: Option<f64> = None;
        let mut row_start = Vector3::ZERO;
        let mut row_index = 0;
        let mut advance = 0.0;
        let align = match (mtext.attachment_point as i32 - 1).rem_euclid(3) {
            1 => 0.5,
            2 => 1.0,
            _ => 0.0,
        };
        let shift_line = |line: &mut [EntityType], advance: f64| {
            if align == 0.0 {
                return;
            }
            for part in line {
                if let EntityType::Text(text) = part {
                    // A plain line is already aligned as one TEXT; formatted
                    // spans are left-justified individually within the line.
                    if text.alignment_point.is_none() {
                        text.insertion_point = text.insertion_point - x_axis * (align * advance);
                    }
                }
            }
        };
        for index in 0..parts.len() {
            let EntityType::Text(text) = &parts[index] else {
                continue;
            };
            let place = to_drawing * text.insertion_point;
            let y = (place - mtext.insertion_point).dot(&y_axis);
            let new_column = mtext.column_data.column_type != 0
                && index > row_index
                && (place - row_start).dot(&x_axis) >= mtext.rectangle_width + mtext.column_data.gutter;
            if new_column || row_y.is_none_or(|previous| (previous - y).abs() > 1e-7) {
                shift_line(&mut parts[row_index..index], advance);
                row_index = index;
                row_y = Some(y);
                row_start = place;
                advance = 0.0;
            } else if tabs.get(index).copied().unwrap_or(false) {
                advance = f64::max(advance, (place - row_start).dot(&x_axis));
            }
            if let EntityType::Text(text) = &mut parts[index] {
                // MTEXT runs have a relative inline width, not a saved TEXT
                // width. Apply their style before measuring or drawing.
                let style_width = super::style::text_style(self.doc, &text.style)
                    .map_or(1.0, |style| super::text_draw::effective_width(style.width_factor));
                text.width_factor *= style_width;
                text.insertion_point = row_start + x_axis * advance;
                if text.alignment_point.is_some() {
                    text.alignment_point = Some(text.insertion_point);
                }
                advance += self.text_advance(text);
            }
        }
        shift_line(&mut parts[row_index..], advance);
    }

    /// The background mask (flag 1, in the drawing's background colour with
    /// flag 2) under an MTEXT's laid-out lines and its text frame (flag 16)
    /// around them (#1080): the lines' extents, at least the defined width,
    /// grown on every side by `background_scale` - 1 times the text height.
    /// Where the ink of `text` lies: left, bottom, right and top from the start
    /// of its baseline, along and across the text. `None` when nothing in it
    /// has ink.
    fn ink_box(&mut self, text: &Text) -> Option<[f64; 4]> {
        let height = text.height.abs();
        let width_factor = super::text_draw::effective_width(text.width_factor);
        let mut ink = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        let mut add = |left: f64, bottom: f64, right: f64, top: f64| {
            ink = [ink[0].min(left), ink[1].min(bottom), ink[2].max(right), ink[3].max(top)];
        };
        let mut pen = 0.0;
        let cap = self.cap_ratio(&text.style);
        let ttf = match self.font_for(&text.style)? {
            FaceFont::TrueType(font) => Some(font.clone()),
            FaceFont::Shape { .. } => None,
        };
        let Some(font) = ttf else {
            let Some(FaceFont::Shape { font, .. }) = self.font_for(&text.style) else {
                return None;
            };
            let y = height / font.above();
            let x = y * width_factor;
            for ch in super::text_draw::glyph_chars(&text.value, |ch| font.contains_number(ch as u16)) {
                let (chains, advance) = font.glyph_for_char(ch);
                for p in chains.iter().flatten() {
                    add((pen + p.x) * x, p.y * y, (pen + p.x) * x, p.y * y);
                }
                pen += advance;
            }
            return (ink[0] <= ink[2]).then_some(ink);
        };
        // A TEXT height is a cap height; the font measures in ems.
        #[cfg(feature = "render")]
        {
            let y = height / cap;
            let x = y * width_factor;
            let font = self.ttf_font(&font)?;
            for ch in super::text_draw::glyph_chars(&text.value, |ch| font.lookup_glyph_index(ch) != 0) {
                let glyph = font.metrics(ch, 1000.0);
                let b = glyph.bounds;
                if b.width > 0.0 && b.height > 0.0 {
                    let left = pen + f64::from(b.xmin) / 1000.0;
                    add(
                        left * x,
                        f64::from(b.ymin) / 1000.0 * y,
                        (left + f64::from(b.width) / 1000.0) * x,
                        f64::from(b.ymin + b.height) / 1000.0 * y,
                    );
                }
                pen += f64::from(glyph.advance_width) / 1000.0;
            }
            (ink[0] <= ink[2]).then_some(ink)
        }
        #[cfg(not(feature = "render"))]
        {
            let _ = (height, cap, width_factor, font, pen, &mut add);
            None
        }
    }

    /// The width and height of the ink of `mtext`, laid out as it is drawn.
    fn mtext_ink_size(&mut self, mtext: &crate::entities::MText) -> Option<(f64, f64)> {
        let mut parts = crate::entities::modification::explode::explode_mtext_for_display(mtext);
        self.layout_mtext_parts(mtext, &mut parts);
        let (x_axis, y_axis) = mtext_text_axes(mtext);
        let mut all = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        for part in &parts {
            let EntityType::Text(text) = part else {
                continue;
            };
            let Some(ink) = self.ink_box(text) else {
                continue;
            };
            let relative = text.insertion_point - mtext.insertion_point;
            let advance = self.text_advance(text) / self.cap_ratio(&text.style);
            let x = relative.dot(&x_axis)
                - match text.horizontal_alignment {
                    crate::entities::TextHorizontalAlignment::Center => advance / 2.0,
                    crate::entities::TextHorizontalAlignment::Right => advance,
                    _ => 0.0,
                };
            let y = relative.dot(&y_axis);
            all = [
                all[0].min(x + ink[0]),
                all[1].min(y + ink[1]),
                all[2].max(x + ink[2]),
                all[3].max(y + ink[3]),
            ];
        }
        (all[0] <= all[2]).then_some((all[2] - all[0], all[3] - all[1]))
    }

    fn draw_mtext_background(
        &mut self,
        mtext: &crate::entities::MText,
        parts: &[EntityType],
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: &EntityRef,
    ) {
        let flags = mtext.background_fill_flags;
        // Flag 2 only says what colour a mask has: on its own there is none.
        if flags & (1 | 16) == 0 {
            return;
        }
        let (x_axis, y_axis) = mtext_text_axes(mtext);
        let (mut min, mut max) = ([f64::MAX; 2], [f64::MIN; 2]);
        // Sideways the box goes round the ink: not round a letter's side
        // bearings, nor a space at the end of a line.
        let mut sides = [f64::MAX, f64::MIN];
        for part in parts {
            let EntityType::Text(text) = part else {
                continue;
            };
            let relative = text.insertion_point - mtext.insertion_point;
            let (x, y) = (relative.dot(&x_axis), relative.dot(&y_axis));
            let advance = self.text_advance(text) / self.cap_ratio(&text.style);
            // A centred or right line hangs from its point, not right of it.
            let x = x - match text.horizontal_alignment {
                crate::entities::TextHorizontalAlignment::Center => advance / 2.0,
                crate::entities::TextHorizontalAlignment::Right => advance,
                _ => 0.0,
            };
            min = [min[0].min(x), min[1].min(y)];
            max = [max[0].max(x + advance), max[1].max(y + text.height.abs())];
            if let Some(ink) = self.ink_box(text) {
                sides = [sides[0].min(x + ink[0]), sides[1].max(x + ink[2])];
            }
        }
        if min[0] > max[0] {
            return;
        }
        if sides[0] <= sides[1] {
            (min[0], max[0]) = (sides[0], sides[1]);
        }
        if mtext.rectangle_width > 0.0 {
            use crate::entities::AttachmentPoint as At;
            let width = mtext.rectangle_width;
            let left = match mtext.attachment_point {
                At::TopLeft | At::MiddleLeft | At::BottomLeft => 0.0,
                At::TopCenter | At::MiddleCenter | At::BottomCenter => -width / 2.0,
                At::TopRight | At::MiddleRight | At::BottomRight => -width,
            };
            (min[0], max[0]) = (min[0].min(left), max[0].max(left + width));
        }
        let margin = (mtext.background_scale - 1.0).max(0.0) * mtext.height.abs();
        let corner = |x: f64, y: f64| {
            transform.apply(mtext.insertion_point + x_axis * x + y_axis * y)
        };
        let ring = [
            corner(min[0] - margin, min[1] - margin),
            corner(max[0] + margin, min[1] - margin),
            corner(max[0] + margin, max[1] + margin),
            corner(min[0] - margin, max[1] + margin),
        ];
        if flags & 1 != 0 {
            let triangles = fan_triangles(&ring);
            if flags & 2 != 0 {
                // The drawing's background: the GPU supplies it.
                self.emit_fill(&triangles, entity, frame, source.clone(), true);
            } else {
                let mut filled = entity.clone();
                filled.common_mut().color = mtext.background_color;
                self.emit_fill(&triangles, &filled, frame, source.clone(), false);
            }
        }
        if flags & 16 != 0 {
            let outline = [ring[0], ring[1], ring[2], ring[3], ring[0]];
            self.emit_dedicated(&outline, entity, frame, source.clone());
        }
    }

    /// Cap height as a part of the em, to turn an advance measured at a TEXT
    /// height into the drawn width.
    fn cap_ratio(&mut self, style: &str) -> f64 {
        match self.font_for(style) {
            Some(FaceFont::TrueType(font)) => {
                #[cfg(feature = "render")]
                {
                    let font = font.clone();
                    self.ttf_font(&font)
                        .map_or(1.0, |f| f.metrics('H', 1000.0).height as f64 / 1000.0)
                }
                #[cfg(not(feature = "render"))]
                {
                    let _ = font;
                    1.0
                }
            }
            _ => 1.0,
        }
    }

    fn text_advance(&mut self, text: &Text) -> f64 {
        let height = text.height.abs();
        if height <= 1e-12 {
            return 0.0;
        }
        let width_factor = super::text_draw::effective_width(text.width_factor);
        let fallback =
            crate::entities::text::estimated_width_in_heights(&text.value) * height * width_factor;
        let Some(face) = self.font_for(&text.style) else {
            return fallback;
        };
        match face {
            FaceFont::Shape { font, .. } => {
                super::text_draw::glyph_chars(&text.value, |ch| font.contains_number(ch as u16))
                    .map(|ch| font.glyph_for_char(ch).1)
                    .sum::<f64>()
                    * height
                    / font.above()
                    * width_factor
            }
            FaceFont::TrueType(font) => {
                #[cfg(feature = "render")]
                {
                    let font = font.clone();
                    let Some(font) = self.ttf_font(&font) else {
                        return fallback;
                    };
                    super::text_draw::glyph_chars(&text.value, |ch| font.lookup_glyph_index(ch) != 0)
                        .map(|ch| font.metrics(ch, 1.0).advance_width as f64)
                        .sum::<f64>()
                        * height
                        * width_factor
                }
                #[cfg(not(feature = "render"))]
                {
                    let _ = font;
                    fallback
                }
            }
        }
    }

    fn ordered_handles(&self, record: &crate::tables::BlockRecord) -> Vec<Handle> {
        let handles = record.entity_handles.clone();
        let operation = if self.skip_non_plot_layers { 32 } else { 4 | 16 };
        if self.look().header().sort_entities & operation == 0 {
            return handles;
        }
        let Some(table) = sort_table(self.doc, record, &self.sort_tables) else {
            return handles;
        };
        let mut ordered: Vec<(u64, usize, Handle)> = handles
            .into_iter()
            .enumerate()
            .map(|(index, handle)| {
                let key = table.get_sort_handle(handle).unwrap_or(handle).value();
                (key, index, handle)
            })
            .collect();
        ordered.sort_by(|left, right| left.0.cmp(&right.0).then(left.1.cmp(&right.1)));
        ordered.into_iter().map(|(_, _, handle)| handle).collect()
    }

    fn emit_dedicated(
        &mut self,
        points: &[Vector3],
        entity: &EntityType,
        frame: &Frame,
        source: EntityRef,
    ) {
        self.emit_path(points, entity, frame, source, DrawPath::Dedicated);
    }

    fn emit_path(
        &mut self,
        points: &[Vector3],
        entity: &EntityType,
        frame: &Frame,
        source: EntityRef,
        path: DrawPath,
    ) {
        let marks = self.resolve_stroke_marks(entity, frame);
        let marks = self.measured_marks(marks, || points.to_vec(), entity, frame, &source);
        let paint = self.stroke_paint(entity, frame, marks);
        self.emit_path_painted(points, entity, frame, source, path, &paint);
    }

    fn stroke_paint(
        &mut self,
        entity: &EntityType,
        frame: &Frame,
        marks: Vec<super::style::PatternMark>,
    ) -> StrokePaint {
        let style = self.styles.share(resolve_style(
            self.look(),
            entity.common(),
            frame,
            &self.visual,
            self.sheet,
            self.plot_weight_scale,
        ));
        let lengths = marks.iter().map(|mark| mark.length).collect();
        StrokePaint { style, marks, lengths }
    }

    fn resolve_stroke_marks(&mut self, entity: &EntityType, frame: &Frame) -> Vec<super::style::PatternMark> {
        let marks = pattern_elements(
            self.look(),
            entity.common(),
            frame,
            &self.visual,
            self.pattern_scale,
            self.block_scale,
        );
        self.drawable_marks(marks, entity)
    }

    fn emit_path_painted(
        &mut self,
        points: &[Vector3],
        entity: &EntityType,
        frame: &Frame,
        source: EntityRef,
        path: DrawPath,
        paint: &StrokePaint,
    ) {
        let whole = self.keeps_pattern(&paint.marks);
        self.scene.dash_vertices += emit_chain(
            &mut self.scene.strokes,
            points,
            &paint.lengths,
            std::sync::Arc::clone(&paint.style),
            source.clone(),
            path,
            whole.then_some(&mut self.patterns),
        );
        self.place_complex(points, &paint.marks, &paint.lengths, entity, frame, source);
    }

    fn emit_plain(
        &mut self,
        points: &[Vector3],
        lengths: &[f64],
        style: std::sync::Arc<super::scene::Style>,
        source: EntityRef,
    ) {
        self.scene.dash_vertices += emit_chain(
            &mut self.scene.strokes,
            points,
            lengths,
            style,
            source,
            DrawPath::Dedicated,
            None,
        );
    }

    /// Whether a curve with `marks` keeps its pattern whole: in
    /// [`LinetypeMode::Pattern`](super::LinetypeMode::Pattern), unless a mark
    /// draws text or a shape (those curves stay cut, their marks placed
    /// between the dashes).
    fn keeps_pattern(&self, marks: &[super::style::PatternMark]) -> bool {
        self.linetype_mode == super::LinetypeMode::Pattern
            && !self.measuring
            && !marks.iter().any(is_complex_mark)
    }

    fn place_complex(
        &mut self,
        points: &[Vector3],
        marks: &[super::style::PatternMark],
        lengths: &[f64],
        entity: &EntityType,
        frame: &Frame,
        source: EntityRef,
    ) {
        if !marks.iter().any(is_complex_mark) {
            return;
        }
        let length = polyline_length(points);
        fitted_elements(length, lengths, !self.seam_ends && chain_is_closed(points), |index, start, end| {
            let mark = &marks[index];
            if is_complex_mark(mark) {
                if let Some((position, tangent)) = point_along(points, (start + end) * 0.5) {
                    self.place_mark(position, tangent, mark, entity, frame, source.clone());
                }
            }
        });
    }

    /// Draw the text or shape of one complex linetype mark for the curve
    /// point `position` with direction `tangent`.
    fn place_mark(
        &mut self,
        position: Vector3,
        tangent: Vector3,
        mark: &super::style::PatternMark,
        entity: &EntityType,
        frame: &Frame,
        source: EntityRef,
    ) {
        let saved = self.mark_style_scope.replace(mark.style_scope);
        let mut angle = if mark.absolute {
            mark.rotation
        } else {
            tangent.y.atan2(tangent.x) + mark.rotation
        };
        let glyph_transform = self.active_transform;
        let glyph_scale = glyph_transform
            .apply_rotation(Vector3::UNIT_X)
            .length()
            .max(1e-9);
        let deferred = mark.text.is_some() && self.defer_text();
        let raw = mark.text.as_deref().unwrap_or_default();
        let decoded = (!deferred && raw.contains("%%"))
            .then(|| crate::entities::mtext_format::decode_single_line(raw));
        let text = decoded.as_ref().map_or(raw, |value| value.text.as_str());
        let lines = decoded.as_ref().map_or(&[][..], |value| value.lines.as_slice());
        let shape_scale = if !deferred && matches!(
            self.font_for(mark.style_name.as_ref()),
            Some(FaceFont::Shape { .. })
        ) {
            glyph_scale
        } else {
            1.0
        };
        let height = mark.scale.abs().max(1e-6) * shape_scale;
        let width_factor = super::style::text_style(self.style_owner(), mark.style_name.as_ref())
            .map_or(1.0, |style| style.width_factor);
        let mut turned = Vector3::ZERO;
        if mark.upright {
            let steep = angle.sin().abs();
            if angle.cos() < 0.0 && steep < 0.999 {
                // Text turns about its own middle, so that it stays where it
                // lay: its corner goes to the opposite one.
                if mark.text.is_some() && !deferred {
                    let style = mark.style_name.as_ref();
                    let mut measured = Text::new();
                    measured.value = text.to_string();
                    measured.height = height;
                    measured.style = style.to_string();
                    measured.width_factor = width_factor;
                    let width = self.text_advance(&measured) / self.cap_ratio(style);
                    let (sin, cos) = angle.sin_cos();
                    turned = (Vector3::new(cos, sin, 0.0) * width
                        + Vector3::new(-sin, cos, 0.0) * height)
                        * glyph_scale;
                }
                angle += std::f64::consts::PI;
            }
        }
        let side = Vector3::new(-tangent.y, tangent.x, 0.0);
        let anchor = position + tangent * mark.offset_along + side * mark.offset_perp + turned;
        self.draw_label_with_transforms(
            &super::text_draw::GlyphLabel {
                text,
                shape_number: mark.shape_number,
                insertion: anchor,
                alignment: anchor,
                use_alignment: false,
                height,
                rotation: angle,
                width_factor,
                oblique: 0.0,
                horizontal: 0,
                vertical: 0,
                normal: Vector3::UNIT_Z,
                backward: false,
                upside_down: false,
                lines,
            },
            mark.style_name.as_ref(),
            entity,
            frame,
            &Transform::identity(),
            &glyph_transform,
            source,
        );
        self.mark_style_scope = saved;
    }

    fn emit_dot(
        &mut self,
        points: &[Vector3],
        entity: &EntityType,
        frame: &Frame,
        source: EntityRef,
    ) {
        let mut style = resolve_style(
            self.look(),
            entity.common(),
            frame,
            &self.visual,
            self.sheet,
            self.plot_weight_scale,
        );
        if self.skip_non_plot_layers && matches!(entity, EntityType::Point(_)) {
            style.lineweight_mm = 0.0;
        }
        self.scene.strokes.push(Stroke {
            points: points.to_vec(),
            closed: false,
            dot: true,
            style: self.styles.share(style),
            source,
            path: DrawPath::Dedicated,
            curves: Vec::new(),
            pattern: None,
            order: 0,
        });
    }

    fn emit_analytic(
        &mut self,
        curves: &[Curve],
        samples: &[Vector3],
        entity: &EntityType,
        frame: &Frame,
        source: EntityRef,
    ) {
        let marks = self.resolve_stroke_marks(entity, frame);
        let marks = self.measured_marks(
            marks,
            || curve_polyline(curves, samples),
            entity,
            frame,
            &source,
        );
        let paint = self.stroke_paint(entity, frame, marks);
        self.emit_analytic_painted(curves, samples, entity, frame, source, &paint);
    }

    fn emit_analytic_painted(
        &mut self,
        curves: &[Curve],
        samples: &[Vector3],
        entity: &EntityType,
        frame: &Frame,
        source: EntityRef,
        paint: &StrokePaint,
    ) {
        let whole = self.keeps_pattern(&paint.marks);
        self.scene.dash_vertices += emit_curve_chain(
            &mut self.scene.strokes,
            curves,
            samples,
            &paint.lengths,
            std::sync::Arc::clone(&paint.style),
            source.clone(),
            DrawPath::Dedicated,
            (self.curve_samples, self.seam_ends),
            whole.then_some(&mut self.patterns),
        );
        if paint.marks.iter().any(is_complex_mark) {
            let along = curve_polyline(curves, samples);
            self.place_complex(&along, &paint.marks, &paint.lengths, entity, frame, source);
        }
    }

    /// Draw the band where the linetype has ink, interpolating the width at
    /// either end of each dash.
    fn emit_wide_polyline(
        &mut self,
        band: WidePolyline,
        entity: &EntityType,
        frame: &Frame,
        source: EntityRef,
    ) {
        let WidePolyline { points, widths, breaks, mut segments, joins, ocs, placement } = band;
        let world = |point| placement.apply(ocs * point);
        let points = points.as_slice();
        let steps = breaks.as_slice();
        let marks = pattern_elements(
            self.look(),
            entity.common(),
            frame,
            &self.visual,
            self.pattern_scale,
            self.block_scale,
        );
        let marks = self.drawable_marks(marks, entity);
        let marks = self.measured_marks(marks, || points.to_vec(), entity, frame, &source);
        let lengths: Vec<f64> = marks.iter().map(|mark| mark.length).collect();
        let has_width = widths.iter().any(|&(from, to)| from > 1e-9 || to > 1e-9);
        let total = if lengths.len() < 2 || !has_width { 0.0 } else { polyline_length(points) };
        let chains = || {
            let mut index = 0;
            steps.iter().map(move |&count| {
                let first = index;
                index += count;
                &points[first..=index]
            })
        };
        // A plot lays the pattern of an arc along its outer edge. Measured
        // only where each segment has a pattern of its own.
        let outer: Vec<f64> = segments.iter()
            .map(|segment| if self.skip_non_plot_layers { segment.outer_edge() } else { 1.0 }).collect();
        let mut left = self.remaining_vertices();
        let patterned = lengths.len() >= 2 && has_width;
        let ink_elements = lengths.iter().filter(|&&length| length >= 0.0).count();
        let (repeats, intervals) = if !patterned {
            (0, 0)
        } else if steps.is_empty() {
            fitted_work(total, &lengths, chain_is_closed(points), ink_elements)
        } else {
            chains().zip(&outer).fold((0usize, 0usize), |(repeats, runs), (chain, outer)| {
                let (r, n) = fitted_work(polyline_length(chain) * outer, &lengths, false, ink_elements);
                (repeats.saturating_add(r), runs.saturating_add(n))
            })
        };
        let period: f64 = lengths.iter().map(|length| length.abs()).sum();
        let dense = patterned && (repeats as f64 > MAX_PATTERN_REPEATS
            || (period > 1e-12 && total / period > MAX_PATTERN_REPEATS));
        if !dense && intervals > left {
            self.exhaust_vertices(entity, &source);
            return;
        }
        let runs = if !patterned || dense {
            Vec::new()
        } else if steps.is_empty() {
            fit_runs(total, &lengths, chain_is_closed(points))
        } else {
            let mut offset = 0.0;
            let mut result = Vec::new();
            for (chain, outer) in chains().zip(&outer) {
                let length = polyline_length(chain);
                for run in fit_runs(length * outer, &lengths, false) {
                    match run {
                        Run::Dash { start, end } => {
                            let (start, end) = (start / outer + offset, end / outer + offset);
                            if let Some(Run::Dash { end: prior, .. }) = result.last_mut() {
                                if (*prior - start).abs() <= 1e-9 {
                                    *prior = end;
                                    continue;
                                }
                            }
                            result.push(Run::Dash { start, end });
                        }
                        Run::Dot { at } => result.push(Run::Dot { at: at / outer + offset }),
                    }
                }
                offset += length;
            }
            result
        };
        let mut thin_style = None;
        let mut thin = |compiler: &mut Self, a, b| {
            let style = thin_style.get_or_insert_with(|| compiler.styles.share(resolve_style(
                compiler.look(), entity.common(), frame, &compiler.visual, compiler.sheet, compiler.plot_weight_scale,
            )));
            compiler.emit_plain(&[a, b], &[], std::sync::Arc::clone(style), source.clone());
        };
        let mut charge = |needed: usize| {
            if let Some(rest) = left.checked_sub(needed) {
                left = rest;
                true
            } else {
                false
            }
        };
        let continuous = runs.is_empty()
            || matches!(runs.as_slice(), [Run::Dash { start, end }] if *start <= 1e-9 && (*end - total).abs() <= 1e-9);
        // On a sheet an arc stays within 0.01 mm of its edge. The size of a
        // model plot is not known here.
        let paper = self.scene.sheet_units_per_mm;
        let size = [Vector3::UNIT_X, Vector3::UNIT_Y].map(|axis| placement.apply_rotation(ocs * axis).length());
        let tolerance = (paper > 0.0).then(|| 0.01 * paper / size[0].max(size[1]).max(1e-12));
        // A plot joins the pieces of a wide line at its corners only when its
        // linetype is continuous. Those of any other end square, also where
        // the line comes out unbroken.
        let open = self.skip_non_plot_layers && self.visual.linetypes
            && super::style::broken_linetype(self.look(), entity.common(), frame).is_some();
        if open {
            for segment in &mut segments {
                segment.end_radius = None;
            }
        }
        let triangles = if continuous {
            let mut solid = Vec::new();
            for band in segments.iter().filter(|segment| segment.has_band())
                .flat_map(|segment| segment.band(0.0, 1.0, tolerance))
            {
                if !charge(6) {
                    self.exhaust_vertices(entity, &source);
                    return;
                }
                solid.extend(band.map(world));
            }
            for (_, a, b) in joins.into_iter().filter(|_| !open) {
                let (corner, len) = wide_corner(a, b);
                if !charge(len) {
                    self.exhaust_vertices(entity, &source);
                    return;
                }
                solid.extend(corner[..len].iter().copied().map(world));
            }
            for (pair, &(from, to)) in points.windows(2).zip(&widths) {
                if from <= 1e-9 && to <= 1e-9 {
                    if !charge(2) {
                        self.exhaust_vertices(entity, &source);
                        return;
                    }
                    thin(self, pair[0], pair[1]);
                }
            }
            solid
        } else {
            let corner = |step| joins.binary_search_by_key(&step, |(step, _, _)| *step).ok()
                .map_or(([Vector3::ZERO; 6], 0), |index| {
                    let (_, a, b) = joins[index];
                    wide_corner(a, b)
                });
            // The segment each step of the path belongs to, and the fraction
            // of that segment at a fraction of the step.
            let owners: Vec<_> = segments.iter()
                .flat_map(|segment| (1..segment.samples.len()).map(move |step| (segment, step - 1))).collect();
            let place = |step: usize, along: f64| {
                let (segment, first): (&WideSegment, usize) = owners[step];
                (segment, (first as f64 + along) / (segment.samples.len() - 1) as f64)
            };
            let mut triangles = Vec::new();
            let mut prior_tail = None;
            let mut head = false;
            let mut previous_dot = None;
            let plot = self.skip_non_plot_layers;
            let mut edge_style = None;
            let mut draw_edge = |compiler: &mut Self, step: usize, along: f64| {
                let (segment, at) = place(step, along);
                let edge = segment.edge(at).map(world);
                let style = edge_style.get_or_insert_with(|| {
                    let mut style = resolve_style(compiler.look(), entity.common(), frame, &compiler.visual,
                        compiler.sheet, compiler.plot_weight_scale);
                    style.lineweight_mm = 0.0;
                    compiler.styles.share(style)
                });
                compiler.emit_plain(&edge, &[], std::sync::Arc::clone(style), source.clone());
            };
            if !visit_segment_pieces_at(points, &runs, |piece, step, offset| match piece {
                SegmentPiece::Dot(point) => {
                    if previous_dot == Some(point) {
                        return true;
                    }
                    let mark_width = widths[step].0 + (widths[step].1 - widths[step].0) * offset;
                    let transverse = plot && mark_width > 1e-9;
                    if !charge(if transverse { 2 } else { 1 }) {
                        return false;
                    }
                    previous_dot = Some(point);
                    if transverse {
                        draw_edge(self, step, offset);
                    } else {
                        self.emit_dot(&[point], entity, frame, source.clone());
                    }
                    true
                }
                SegmentPiece::Dash { start, end, step, along } => {
                    let (from, to) = widths[step];
                    let width = |t: f64| from + (to - from) * t;
                    let (w0, w1) = (width(along.0), width(along.1));
                    if !open && along.0 <= 1e-9 {
                        if step == 0 {
                            head = true;
                        } else if prior_tail == Some(step - 1) {
                            let (corner, len) = corner(step);
                            if !charge(len) {
                                return false;
                            }
                            triangles.extend(corner[..len].iter().copied().map(world));
                        }
                    }
                    prior_tail = (along.1 >= 1.0 - 1e-9).then_some(step);
                    if w0 <= 1e-9 && w1 <= 1e-9 {
                        if !charge(2) {
                            return false;
                        }
                        thin(self, start, end);
                    } else {
                        let ((segment, from), (_, to)) = (place(step, along.0), place(step, along.1));
                        for band in segment.band(from, to, tolerance) {
                            if !charge(6) {
                                return false;
                            }
                            triangles.extend(band.map(world));
                        }
                    }
                    true
                }
            }) {
                self.exhaust_vertices(entity, &source);
                return;
            }
            if plot && lengths.contains(&0.0) && !chain_is_closed(points) {
                if let Some(step) = prior_tail.filter(|&step| step + 1 == widths.len() && widths[step].1 > 1e-9) {
                    if !charge(2) {
                        self.exhaust_vertices(entity, &source);
                        return;
                    }
                    draw_edge(self, step, 1.0);
                }
            }
            if head && prior_tail == widths.len().checked_sub(1) {
                let (corner, len) = corner(widths.len());
                if !charge(len) {
                    self.exhaust_vertices(entity, &source);
                    return;
                }
                triangles.extend(corner[..len].iter().copied().map(world));
            }
            triangles
        };
        if !triangles.is_empty() {
            self.emit_fill(&triangles, entity, frame, source.clone(), false);
        }
        if dense {
            return;
        }
        if steps.is_empty() {
            self.place_complex(points, &marks, &lengths, entity, frame, source);
        } else if marks.iter().any(is_complex_mark) {
            for chain in chains() {
                self.place_complex(chain, &marks, &lengths, entity, frame, source.clone());
            }
        }
    }

    fn emit_spline_frame(
        &mut self,
        controls: impl Iterator<Item = Vector3>,
        closed: bool,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let mut points: Vec<_> = controls.map(|p| transform.apply(p)).collect();
        if points.len() < 2 {
            return;
        }
        if closed {
            points.push(points[0]);
        }
        let style = self.styles.share(resolve_style(self.look(), entity.common(), frame, &self.visual, self.sheet, self.plot_weight_scale));
        self.emit_plain(&points, &[], style, source);
    }

    fn starts_closed_pattern_at_next_vertex(&self, entity: &EntityType, frame: &Frame, closed: bool) -> bool {
        closed && self.skip_non_plot_layers && self.visual.linetypes && !self.measuring
            && super::style::patterned_linetype(self.look(), entity.common(), frame)
                .is_some_and(|(_, pattern)| pattern.elements.first().is_some_and(|mark| mark.length > 0.0))
    }

    fn restarts_pattern(&self, entity: &EntityType, frame: &Frame, continuous: bool) -> bool {
        !continuous
            && self.visual.linetypes
            && !self.measuring
            && super::style::patterned_linetype(self.look(), entity.common(), frame).is_some()
    }

    fn emit_polyline_chain(
        &mut self,
        points: &[Vector3],
        entity: &EntityType,
        frame: &Frame,
        source: EntityRef,
        continuous: bool,
    ) {
        if is_one_point(points) {
            self.emit_dot(&points[..1], entity, frame, source);
            return;
        }
        if !self.restarts_pattern(entity, frame, continuous) {
            self.emit_dedicated(points, entity, frame, source);
            return;
        }
        let marks = self.resolve_stroke_marks(entity, frame);
        let paint = self.stroke_paint(entity, frame, marks);
        if paint.marks.is_empty() {
            self.emit_path_painted(points, entity, frame, source, DrawPath::Dedicated, &paint);
        } else {
            for segment in points.windows(2) {
                self.emit_path_painted(segment, entity, frame, source.clone(), DrawPath::Dedicated, &paint);
            }
        }
    }

    fn emit_vertex_curves(
        &mut self,
        segments: impl Iterator<Item = WideSegment>,
        normal: Vector3,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let marks = self.resolve_stroke_marks(entity, frame);
        let paint = self.stroke_paint(entity, frame, marks);
        let ocs = Matrix3::arbitrary_axis(normal);
        let to_world = |p| transform.apply(ocs * p);
        let mut joined_curves = Vec::new();
        let mut joined_samples = Vec::new();
        for segment in segments {
            if let Some((&start, &end)) = segment.samples.first().zip(segment.samples.last()) {
                let curve = map_curve(bulge_curve(start, end, segment.bulge), &to_world);
                if paint.marks.is_empty() {
                    let skip = usize::from(!joined_samples.is_empty());
                    joined_samples.extend(segment.samples.into_iter().skip(skip).map(to_world));
                    joined_curves.push(curve);
                } else {
                    let samples: Vec<_> = segment.samples.into_iter().map(to_world).collect();
                    self.emit_analytic_painted(std::slice::from_ref(&curve), &samples, entity, frame, source.clone(), &paint);
                }
            }
        }
        if paint.marks.is_empty() {
            self.emit_analytic_painted(&joined_curves, &joined_samples, entity, frame, source, &paint);
        }
    }

    fn emit_lwpolyline(
        &mut self,
        poly: &LwPolyline,
        transform: &Transform,
        entity: &EntityType,
        frame: &Frame,
        source: EntityRef,
    ) {
        let continuous = lw_pattern_continues(poly, self.skip_non_plot_layers);
        let next = self.starts_closed_pattern_at_next_vertex(entity, frame, poly.is_closed && continuous);
        if lw_has_bulge(poly) {
            if self.restarts_pattern(entity, frame, continuous) {
                self.emit_vertex_curves(lwpolyline_wide_segments(poly), poly.normal, entity, frame, transform, source);
            } else {
                let mut curves: Vec<_> = lwpolyline_curves(poly).into_iter()
                    .map(|curve| transform_curve(transform, curve)).collect();
                let points = if next && !curves.is_empty() {
                    curves.rotate_left(1);
                    Vec::new()
                } else {
                    world(transform, lwpolyline_points(poly))
                };
                self.emit_analytic(&curves, &points, entity, frame, source);
            }
        } else {
            let mut points = world(transform, lwpolyline_points(poly));
            if next {
                shift_closed_start(&mut points);
            }
            self.emit_polyline_chain(&points, entity, frame, source, continuous);
        }
    }

    fn emit_polyline2d(
        &mut self,
        poly: &crate::entities::Polyline2D,
        transform: &Transform,
        entity: &EntityType,
        frame: &Frame,
        source: EntityRef,
    ) {
        let continuous = old_polyline_pattern_continues(poly, self.skip_non_plot_layers);
        let next = self.starts_closed_pattern_at_next_vertex(entity, frame, poly.is_closed() && continuous);
        if polyline2d_has_bulge(poly) {
            if self.restarts_pattern(entity, frame, continuous) {
                self.emit_vertex_curves(polyline2d_wide_segments(poly), poly.normal, entity, frame, transform, source);
            } else {
                let mut curves: Vec<_> = polyline2d_curves(poly).into_iter()
                    .map(|curve| transform_curve(transform, curve)).collect();
                let points = if next && !curves.is_empty() {
                    curves.rotate_left(1);
                    Vec::new()
                } else {
                    world(transform, polyline2d_points(poly))
                };
                self.emit_analytic(&curves, &points, entity, frame, source);
            }
        } else {
            let mut points = world(transform, polyline2d_points(poly));
            if next {
                shift_closed_start(&mut points);
            }
            self.emit_polyline_chain(&points, entity, frame, source, continuous);
        }
    }

    fn emit_fill(
        &mut self,
        triangles: &[Vector3],
        entity: &EntityType,
        frame: &Frame,
        source: EntityRef,
        background: bool,
    ) {
        self.emit_fill_colors(triangles, Vec::new(), entity, frame, source, background);
    }

    fn emit_fill_colors(
        &mut self,
        triangles: &[Vector3],
        vertex_rgb: Vec<[u8; 3]>,
        entity: &EntityType,
        frame: &Frame,
        source: EntityRef,
        background: bool,
    ) {
        if triangles.len() < 3 {
            self.fallback(entity, frame, source);
            return;
        }
        if let Some(slab) = self.depth_slab {
            match slab.classify(triangles.iter().copied()) {
                Cut::Keep => {}
                Cut::Drop => return,
                Cut::Crosses => self.substitution(source.clone(), kind_of(entity), DiagnosticKind::ClipStandIn),
            }
        }
        let mut style = resolve_style(self.look(), entity.common(), frame, &self.visual, self.sheet, self.plot_weight_scale);
        let background = background
            || self.visual.face_color == visual_style::FaceColorMode::Background
            || (self.visual.faces == visual_style::FaceShading::None
                && self.visual.hidden_removal);
        if !background {
            apply_face_color(&mut style, self.visual.face_color);
        }
        let style = self.styles.share(style);
        if let Some(state) = &mut self.sheet_walk {
            let planar = matches!(entity, EntityType::Solid(_) | EntityType::Hatch(_)
                | EntityType::LwPolyline(_) | EntityType::Polyline2D(_) | EntityType::Wipeout(_));
            if !self.measuring && planar && vertex_rgb.is_empty() && state.options.fills == super::FillMode::Outlines {
                match super::outline::mesh_rings(triangles, &state.clips) {
                    Ok(rings) => {
                        if !rings.is_empty() {
                            state.fills.push(OutlineFill {
                                order: 0, style, background, rule: super::FillRule::NonZero, rings,
                            });
                        }
                        return;
                    }
                    Err(_invalid_boundary) => {
                        self.diagnostic(source.handle, kind_of(entity), DiagnosticKind::ClipStandIn);
                        // Retain the triangle representation if an outline
                        // cannot be made, rather than deleting the fill.
                    }
                }
            }
        }
        self.scene.fills.push(super::scene::Fill {
            triangles: triangles.to_vec(),
            style,
            source,
            path: DrawPath::Dedicated,
            background,
            vertex_rgb,
            normals: Vec::new(),
            lighting: if background {
                visual_style::LightingModel::None
            } else {
                self.visual.lighting
            },
            analytic: None,
            order: 0,
        });
    }

    fn draw_acis(
        &mut self,
        data: &crate::entities::solid3d::AcisData,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let Some(document) = data.parse() else {
            self.fallback(entity, frame, source);
            return;
        };
        let tess = super::tess::tessellate_with_tolerance(&document, self.chord_tolerance);
        if tess.triangles.is_empty() && tess.edges.is_empty() && tess.edge_curves.is_empty() {
            self.fallback(entity, frame, source);
            return;
        }
        let lighting = self.visual.lighting;
        let face_opacity = self.visual.face_opacity;
        let edges_mode = self.visual.edges;
        let wireframe = self.solid_style == super::SolidStyle::Wireframe;
        // Hidden styles draw faces so they can mask edges behind them, even
        // when a custom style leaves the face model off.
        let occluder = self.visual.hidden_removal
            && self.visual.faces == visual_style::FaceShading::None;
        let draw_faces =
            !wireframe && (self.visual.faces != visual_style::FaceShading::None || occluder);
        let analytic_surface = draw_faces
            .then_some(tess.surface.as_ref())
            .flatten()
            .and_then(|surface| transform_surface(transform, surface));
        if draw_faces && !tess.triangles.is_empty() {
            let triangles = world(transform, tess.triangles);
            self.emit_fill(&triangles, entity, frame, source.clone(), occluder);
            if let Some(fill) = self.scene.fills.last_mut() {
                fill.normals = align_normals_to_triangles(
                    &triangles,
                    transform_normals(transform, &tess.normals),
                );
                if lighting == visual_style::LightingModel::None
                    && self.solid_style == super::SolidStyle::Wireframe
                {
                    fill.normals.clear();
                }
                fill.style = self
                    .styles
                    .edit(&fill.style, |style| style.opacity *= face_opacity as f32);
                // The GPU surface pass evaluates the same face analytically.
                // Keeping the triangles lets clipping and picking fall back to
                // the mesh whenever the descriptor cannot be used.
                if fill.style.opacity > 0.0 && !fill.background {
                    fill.analytic = analytic_surface;
                }
            }
        }
        let draw_edges = wireframe || edges_mode != visual_style::EdgeMode::None;
        if draw_edges {
            for edge in &tess.edges {
                if edge.len() >= 2 {
                    self.emit_dedicated(
                        &world(transform, edge.clone()),
                        entity,
                        frame,
                        source.clone(),
                    );
                }
            }
            for curve in &tess.edge_curves {
                let curve = transform_curve(transform, curve.clone());
                let samples = sample_curve(&curve, 16);
                self.emit_analytic(
                    std::slice::from_ref(&curve),
                    &samples,
                    entity,
                    frame,
                    source.clone(),
                );
            }
        }
        if wireframe || edges_mode == visual_style::EdgeMode::Isolines {
            for curve in &tess.isoline_curves {
                let curve = transform_curve(transform, curve.clone());
                let samples = sample_curve(&curve, 16);
                self.emit_analytic(
                    std::slice::from_ref(&curve),
                    &samples,
                    entity,
                    frame,
                    source.clone(),
                );
            }
            for line in &tess.isolines {
                if line.len() >= 2 {
                    self.emit_dedicated(
                        &world(transform, line.clone()),
                        entity,
                        frame,
                        source.clone(),
                    );
                }
            }
        }
    }

    fn draw_mesh_entity(
        &mut self,
        mesh: &crate::entities::Mesh,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let faces = mesh
            .faces
            .iter()
            .map(|face| face.indices().to_vec())
            .collect::<Vec<_>>();
        self.draw_faceted(&mesh.vertices, &faces, entity, frame, transform, source);
    }

    fn draw_polyface(
        &mut self,
        mesh: &crate::entities::PolyfaceMesh,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let vertices = mesh
            .vertices
            .iter()
            .map(|vertex| vertex.location)
            .collect::<Vec<_>>();
        let mut faces = Vec::new();
        let mut edges = Vec::new();
        for face in &mesh.faces {
            let indices = [
                face.index1,
                face.index2,
                face.index3,
                if face.is_quad() { face.index4 } else { 0 },
            ];
            let mut polygon = Vec::new();
            for (edge_index, index) in indices.into_iter().enumerate() {
                if index == 0 {
                    continue;
                }
                let slot = index.unsigned_abs() as usize;
                if slot == 0 || slot > vertices.len() {
                    continue;
                }
                polygon.push(slot - 1);
                let invisible = match edge_index {
                    0 => face.is_edge1_invisible(),
                    1 => face.is_edge2_invisible(),
                    2 => face.is_edge3_invisible(),
                    _ => face.is_edge4_invisible(),
                };
                if !invisible {
                    let next = indices
                        .iter()
                        .cycle()
                        .skip(edge_index + 1)
                        .find(|candidate| **candidate != 0)
                        .copied()
                        .unwrap_or(0);
                    let next_slot = next.unsigned_abs() as usize;
                    if next_slot > 0 && next_slot <= vertices.len() {
                        edges.push(vec![vertices[slot - 1], vertices[next_slot - 1]]);
                    }
                }
            }
            if polygon.len() >= 3 {
                faces.push(polygon);
            }
        }
        let mut tess = super::tess::facet_faces(&vertices, &faces);
        tess.edges.clear();
        self.emit_tess(&tess, edges, entity, frame, transform, source);
    }

    fn draw_polygon_mesh(
        &mut self,
        mesh: &crate::entities::polygon_mesh::PolygonMesh,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let vertices = mesh
            .vertices
            .iter()
            .map(|vertex| vertex.location)
            .collect::<Vec<_>>();
        let tess = super::tess::facet_grid(
            &vertices,
            mesh.m_vertex_count.max(0) as usize,
            mesh.n_vertex_count.max(0) as usize,
            mesh.is_closed_m(),
            mesh.is_closed_n(),
        );
        self.emit_tess(&tess, Vec::new(), entity, frame, transform, source);
    }

    fn draw_faceted(
        &mut self,
        vertices: &[Vector3],
        faces: &[Vec<usize>],
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        if faces.is_empty() {
            self.fallback(entity, frame, source);
            return;
        }
        let tess = super::tess::facet_faces(vertices, faces);
        self.emit_tess(&tess, Vec::new(), entity, frame, transform, source);
    }

    fn emit_tess(
        &mut self,
        tess: &super::tess::Tessellation,
        extra_edges: Vec<Vec<Vector3>>,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        if tess.triangles.is_empty() && tess.edges.is_empty() && extra_edges.is_empty() {
            self.fallback(entity, frame, source);
            return;
        }
        let lighting = self.visual.lighting;
        let face_opacity = self.visual.face_opacity;
        let occluder = self.visual.hidden_removal
            && self.visual.faces == visual_style::FaceShading::None;
        let draw_faces = self.solid_style != super::SolidStyle::Wireframe
            && (self.visual.faces != visual_style::FaceShading::None || occluder);
        if draw_faces && !tess.triangles.is_empty() {
            let triangles = world(transform, tess.triangles.clone());
            self.emit_fill(&triangles, entity, frame, source.clone(), occluder);
            if let Some(fill) = self.scene.fills.last_mut() {
                fill.normals = align_normals_to_triangles(
                    &triangles,
                    transform_normals(transform, &tess.normals),
                );
                if lighting == visual_style::LightingModel::None
                    && self.solid_style == super::SolidStyle::Wireframe
                {
                    fill.normals.clear();
                }
                fill.style = self
                    .styles
                    .edit(&fill.style, |style| style.opacity *= face_opacity as f32);
            }
        }
        let draw_edges = self.solid_style == super::SolidStyle::Wireframe
            || self.visual.edges != visual_style::EdgeMode::None;
        if !draw_edges {
            return;
        }
        for edge in tess.edges.iter().chain(extra_edges.iter()) {
            if edge.len() >= 2 {
                self.emit_dedicated(
                    &world(transform, edge.clone()),
                    entity,
                    frame,
                    source.clone(),
                );
            }
        }
    }

    fn draw_light(
        &mut self,
        light: &crate::entities::Light,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let position = light.position;
        let size = 1.0;
        let arms = [
            vec![
                position + Vector3::new(-size, 0.0, 0.0),
                position + Vector3::new(size, 0.0, 0.0),
            ],
            vec![
                position + Vector3::new(0.0, -size, 0.0),
                position + Vector3::new(0.0, size, 0.0),
            ],
            vec![
                position + Vector3::new(0.0, 0.0, -size),
                position + Vector3::new(0.0, 0.0, size),
            ],
        ];
        for arm in arms {
            self.emit_dedicated(&world(transform, arm), entity, frame, source.clone());
        }
        if (light.target - position).length_squared() > 1e-8 {
            self.emit_dedicated(
                &world(transform, vec![position, light.target]),
                entity,
                frame,
                source,
            );
        }
    }

    fn draw_camera(
        &mut self,
        view_handle: Handle,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let Some(view) = self
            .doc
            .views
            .iter()
            .find(|view| view.handle == view_handle)
        else {
            self.omit(source, "Camera", DiagnosticKind::Empty, || "camera view was not found".into());
            return;
        };
        let direction = if view.direction.length_squared() > 1e-12 {
            view.direction.normalize()
        } else {
            Vector3::UNIT_Z
        };
        let distance = view.lens_length.abs().max(1.0);
        let eye = view.target + direction * distance;
        let side = if direction.x.abs() < 0.9 {
            direction.cross(&Vector3::UNIT_X).normalize()
        } else {
            direction.cross(&Vector3::UNIT_Y).normalize()
        };
        let up = side.cross(&direction).normalize();
        let span = distance * 0.2;
        let corners = [
            view.target + side * span + up * span,
            view.target - side * span + up * span,
            view.target - side * span - up * span,
            view.target + side * span - up * span,
        ];
        for index in 0..4 {
            self.emit_dedicated(
                &world(transform, vec![eye, corners[index]]),
                entity,
                frame,
                source.clone(),
            );
            self.emit_dedicated(
                &world(transform, vec![corners[index], corners[(index + 1) % 4]]),
                entity,
                frame,
                source.clone(),
            );
        }
    }

    fn draw_ray(
        &mut self,
        ray: &crate::entities::Ray,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        self.draw_infinite(
            ray.base_point,
            ray.direction,
            false,
            entity,
            frame,
            transform,
            source,
        );
    }

    fn draw_xline(
        &mut self,
        line: &crate::entities::XLine,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        self.draw_infinite(
            line.base_point,
            line.direction,
            true,
            entity,
            frame,
            transform,
            source,
        );
    }

    #[expect(clippy::too_many_arguments, reason = "the line's geometry, the entity it belongs to and the frame and transform it is drawn in")]
    fn draw_infinite(
        &mut self,
        origin: Vector3,
        direction: Vector3,
        both_ways: bool,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        if direction.length_squared() <= 1e-18 {
            self.omit(source, kind_of(entity), DiagnosticKind::Empty, || "direction is zero".into());
            return;
        }
        let direction = direction.normalize();
        let reach = infinite_reach(self.doc);
        let start = if both_ways {
            origin - direction * reach
        } else {
            origin
        };
        let end = origin + direction * reach;
        self.emit_path(
            &world(transform, vec![start, end]),
            entity,
            frame,
            source,
            DrawPath::Infinite,
        );
    }

    #[expect(clippy::too_many_arguments, reason = "the box's geometry and clips, the entity it belongs to and the frame and transform it is drawn in")]
    fn draw_point_cloud_box(
        &mut self,
        min: Vector3,
        max: Vector3,
        clips: &[crate::entities::PointCloudClip],
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        if !extent_is_real(min, max) {
            self.omit(source, kind_of(entity), DiagnosticKind::Empty, || "point cloud extents were not stored".into());
            return;
        }
        self.diagnostic(source.handle, kind_of(entity), DiagnosticKind::ExtentsStandIn);
        self.draw_extent_edges(min, max, entity, frame, transform, source.clone());
        for clip in clips {
            if clip.vertices.len() < 2 {
                continue;
            }
            let mut points: Vec<Vector3> = clip
                .vertices
                .iter()
                .map(|point| Vector3::new(point.x, point.y, min.z))
                .collect();
            points.push(points[0]);
            self.emit_dedicated(&world(transform, points), entity, frame, source.clone());
        }
    }

    fn draw_coordination(
        &mut self,
        data: &crate::entities::CoordinationModelData,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let definition = self
            .doc
            .objects
            .get(&data.definition_handle)
            .and_then(|object| match object {
                crate::objects::ObjectType::ClassObject(class) => match &class.data {
                    crate::objects::ClassObjectData::NavisworksModelDefinition(definition) => {
                        Some(definition)
                    }
                    _ => None,
                },
                _ => None,
            });
        let Some(definition) = definition else {
            self.omit(source, "CoordinationModel", DiagnosticKind::Empty, || "coordination model extents were not stored".into());
            return;
        };
        if !extent_is_real(definition.extents_min, definition.extents_max) {
            self.omit(source, "CoordinationModel", DiagnosticKind::Empty, || "coordination model extents were not stored".into());
            return;
        }
        let scale = if data.unit_factor.is_finite() && data.unit_factor.abs() > 1e-12 {
            data.unit_factor
        } else {
            1.0
        };
        let placement = matrix_from_rows(&data.transform);
        let corners = box_corners(definition.extents_min, definition.extents_max)
            .map(|corner| placement.transform_point(corner * scale));
        for edge in box_edges(&corners) {
            self.emit_dedicated(
                &world(transform, edge.to_vec()),
                entity,
                frame,
                source.clone(),
            );
        }
    }

    fn draw_cached_graphics(
        &mut self,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let kind = kind_of(entity).to_string();
        let Some(graphics) = entity.common().proxy_graphics() else {
            self.scene.skipped.push(SkippedEntity {
                kind,
                reason: "proxy graphics were not stored".to_string(),
                source,
            });
            return;
        };
        if !self.draw_proxy_records(&graphics, entity, frame, transform, source.clone()) {
            self.scene.skipped.push(SkippedEntity {
                kind,
                reason: "proxy graphics had no supported records".to_string(),
                source,
            });
        }
    }

    #[cfg(feature = "aec")]
    fn draw_aec(
        &mut self,
        data: &crate::classes::ToolsetEntity,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let mut drew = false;
        if data.dxf_name.eq_ignore_ascii_case("AEC_MVBLOCK_REF")
            || data.dxf_name.eq_ignore_ascii_case("AEC_MASKBLOCK_REF")
        {
            drew = self.draw_aec_block(data, entity, frame, transform, &source);
        }
        if !drew {
            for profile in &data.profiles {
                if profile.len() >= 2 {
                    self.emit_dedicated(
                        &world(transform, profile.clone()),
                        entity,
                        frame,
                        source.clone(),
                    );
                    drew = true;
                }
            }
        }
        if !drew {
            self.draw_cached_graphics(entity, frame, transform, source);
        }
    }

    #[cfg(feature = "arch")]
    fn draw_arch(
        &mut self,
        data: &crate::classes::ToolsetEntity,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        use crate::classes::aec::arch::ArchKind;

        let mut drew = false;
        match data.arch_kind() {
            ArchKind::Wall => {
                if let Some(wall) = data.straight_wall_geometry() {
                    let direction = wall.end - wall.start;
                    let left = Vector3::new(-direction.y, direction.x, 0.0);
                    if left.length_squared() > 1e-18 {
                        let left = left.normalize();
                        let (right_offset, left_offset) = wall.body_offsets();
                        let (a, b) = (left * right_offset, left * left_offset);
                        let ring = vec![
                            wall.start + a,
                            wall.end + a,
                            wall.end + b,
                            wall.start + b,
                            wall.start + a,
                        ];
                        self.emit_dedicated(&world(transform, ring), entity, frame, source.clone());
                        drew = true;
                    }
                }
            }
            ArchKind::Door | ArchKind::Window | ArchKind::Opening => {
                if let Some(opening) = crate::classes::aec::arch::opening_geometry(data) {
                    for points in opening_symbol(&opening, data.arch_kind()) {
                        self.emit_dedicated(
                            &world(transform, points),
                            entity,
                            frame,
                            source.clone(),
                        );
                    }
                    drew = true;
                }
            }
            ArchKind::Stair => {
                if let Some(stair) = crate::classes::aec::arch::stair_geometry(data) {
                    for points in stair_symbol(&stair) {
                        self.emit_dedicated(
                            &world(transform, points),
                            entity,
                            frame,
                            source.clone(),
                        );
                    }
                    drew = true;
                }
            }
            ArchKind::Railing => {
                if let Some(railing) = crate::classes::aec::arch::railing_geometry(data) {
                    for points in railing_symbol(&railing) {
                        self.emit_dedicated(
                            &world(transform, points),
                            entity,
                            frame,
                            source.clone(),
                        );
                    }
                    drew = true;
                }
            }
            ArchKind::CurtainWall => {
                if let Some(wall) = crate::classes::aec::arch::curtain_wall_geometry(data) {
                    for points in curtain_wall_symbol(&wall) {
                        self.emit_dedicated(
                            &world(transform, points),
                            entity,
                            frame,
                            source.clone(),
                        );
                    }
                    drew = true;
                }
            }
            ArchKind::ColumnGrid | ArchKind::CeilingGrid => {
                if let Some(grid) = crate::classes::aec::arch::grid_geometry(data) {
                    for points in grid_symbol(&grid) {
                        self.emit_dedicated(
                            &world(transform, points),
                            entity,
                            frame,
                            source.clone(),
                        );
                    }
                    drew = true;
                }
            }
            _ => {}
        }
        if !drew {
            self.draw_aec(data, entity, frame, transform, source);
        }
    }

    #[cfg(feature = "aec")]
    /// Draw the block representation referenced by an AEC multi-view block.
    ///
    /// AEC stores the drawable representation in ordinary block records linked
    /// from the `AEC_MVBLOCK_DEF` object. The entity's own profile is only the
    /// bounding box of that block, so map the block extents onto the profile
    /// extents and draw the block itself.
    fn draw_aec_block(
        &mut self,
        data: &crate::classes::ToolsetEntity,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: &EntityRef,
    ) -> bool {
        let decoded = data.decode();
        let Some(placement) = decoded.placement else {
            return false;
        };
        if !placement.rigid || !point_is_finite(placement.origin) {
            return false;
        }

        let mut block_names = Vec::new();
        let mut collect = |object: &crate::classes::ToolsetObject| {
            let object = object.decode();
            for handle in object.handles {
                if let Some(block) = self
                    .doc
                    .block_records
                    .iter()
                    .find(|block| block.handle == Handle::new(handle))
                {
                    if !block.entity_handles.is_empty() {
                        block_names.push(block.name.clone());
                    }
                }
            }
        };
        for handle in &decoded.handles {
            if let Some((_, object)) = self
                .doc
                .objects
                .get(&Handle::new(*handle))
                .and_then(|object| object.toolset_record())
            {
                if object.dxf_name.to_ascii_uppercase().contains("MVBLOCK_DEF")
                    || object.dxf_name.to_ascii_uppercase().contains("MASKBLOCK")
                {
                    collect(object);
                }
            }
        }
        if block_names.is_empty() {
            return false;
        }
        block_names.sort_by_key(|name| aec_block_rank(name));
        block_names.dedup();
        let Some(name) = block_names
            .iter()
            .find(|name| self.doc.block_records.get(name).is_some())
        else {
            return false;
        };

        let Some(source_bounds) = self.block_bounds(name) else {
            return false;
        };
        let Some(target_bounds) = profile_bounds(&data.profiles) else {
            return false;
        };
        let basis = Transform::from_matrix(Matrix4 {
            m: [
                [
                    placement.x_axis.x,
                    placement.y_axis.x,
                    placement.z_axis.x,
                    0.0,
                ],
                [
                    placement.x_axis.y,
                    placement.y_axis.y,
                    placement.z_axis.y,
                    0.0,
                ],
                [
                    placement.x_axis.z,
                    placement.y_axis.z,
                    placement.z_axis.z,
                    0.0,
                ],
                [0.0, 0.0, 0.0, 1.0],
            ],
        });
        let rotated = transform_bounds(&basis, source_bounds.0, source_bounds.1);
        let source_center = (source_bounds.0 + source_bounds.1) * 0.5;
        let target_center = (target_bounds.0 + target_bounds.1) * 0.5;
        let mut scale = Vector3::new(1.0, 1.0, 1.0);
        for (axis, source_axis) in [
            (0, Vector3::UNIT_X),
            (1, Vector3::UNIT_Y),
            (2, Vector3::UNIT_Z),
        ] {
            let source_extent = project_extent(rotated.0, rotated.1, source_axis);
            let target_extent = project_extent(target_bounds.0, target_bounds.1, source_axis);
            if source_extent > 1e-9 && target_extent > 1e-9 {
                let value = target_extent / source_extent;
                if value.is_finite() && value > 0.0 {
                    match axis {
                        0 => scale.x = value,
                        1 => scale.y = value,
                        _ => scale.z = value,
                    }
                }
            }
        }
        if !point_is_finite(scale) {
            return false;
        }
        if scale.x.abs().max(scale.y.abs()).max(scale.z.abs()) > 1.0e6
            || scale.x.abs().min(scale.y.abs()).min(scale.z.abs()) < 1.0e-6
        {
            return false;
        }
        let local = Transform::from_translation(-source_center)
            .then(&basis)
            .then(&Transform::from_scaling(scale))
            .then(&Transform::from_translation(target_center));
        let final_transform = local.then(transform);
        let mut path = source.insert_path.to_vec();
        path.push(entity.common().handle);
        let child_frame = Frame::from_insert(self.look(), frame, entity.common());
        let saved_block_scale = self.block_scale;
        if !self.skip_non_plot_layers {
            self.block_scale *= plane_block_scale(scale.x, scale.y);
        }
        self.walk_block(name, &child_frame, &final_transform, &path);
        self.block_scale = saved_block_scale;
        true
    }

    #[cfg(feature = "arch")]
    fn block_bounds(&self, name: &str) -> Option<(Vector3, Vector3)> {
        let mut min = Vector3::new(f64::INFINITY, f64::INFINITY, f64::INFINITY);
        let mut max = Vector3::new(f64::NEG_INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
        let mut found = false;
        for entity in self.doc.entities_in_block(name) {
            let bounds = entity.as_entity().bounding_box();
            if !bounds.min.x.is_finite()
                || !bounds.min.y.is_finite()
                || !bounds.min.z.is_finite()
                || !bounds.max.x.is_finite()
                || !bounds.max.y.is_finite()
                || !bounds.max.z.is_finite()
            {
                continue;
            }
            min = Vector3::new(
                min.x.min(bounds.min.x),
                min.y.min(bounds.min.y),
                min.z.min(bounds.min.z),
            );
            max = Vector3::new(
                max.x.max(bounds.max.x),
                max.y.max(bounds.max.y),
                max.z.max(bounds.max.z),
            );
            found = true;
        }
        found.then_some((min, max))
    }

    fn draw_proxy_records(
        &mut self,
        graphics: &crate::entities::ProxyGraphics,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) -> bool {
        let mut drew = false;
        for record in &graphics.records {
            match record {
                crate::entities::ProxyGraphicRecord::UnicodeText(text) => {
                    self.draw_label(
                        &super::text_draw::GlyphLabel {
                            text: &text.text,
                            shape_number: None,
                            insertion: text.position,
                            alignment: text.position,
                            use_alignment: false,
                            height: text.height.abs().max(1e-6),
                            rotation: text.direction.y.atan2(text.direction.x),
                            width_factor: if text.width_factor == 0.0 {
                                1.0
                            } else {
                                text.width_factor
                            },
                            oblique: text.oblique_angle,
                            horizontal: 0,
                            vertical: 0,
                            normal: text.normal,
                            backward: false,
                            upside_down: false,
                            lines: &[],
                        },
                        "Standard",
                        entity,
                        frame,
                        transform,
                        source.clone(),
                    );
                    drew = true;
                }
                crate::entities::ProxyGraphicRecord::Unknown {
                    record_type: 6,
                    data,
                } => {
                    if let Some(points) = crate::classes::toolset::polyline_from_type6(data) {
                        self.emit_dedicated(
                            &world(transform, points),
                            entity,
                            frame,
                            source.clone(),
                        );
                        drew = true;
                    }
                }
                crate::entities::ProxyGraphicRecord::FillOff
                | crate::entities::ProxyGraphicRecord::Unknown { .. } => {}
            }
        }
        drew
    }

    fn draw_placed_underlay(
        &mut self,
        underlay: &crate::entities::Underlay,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        if !underlay
            .flags
            .contains(crate::entities::UnderlayDisplayFlags::ON)
        {
            self.omit(source, "Underlay", DiagnosticKind::Invisible, || "underlay is off".into());
            return;
        }
        let kind = if underlay.underlay_type == crate::entities::UnderlayType::Dgn {
            "dgn"
        } else {
            "dwf"
        };
        if underlay
            .flags
            .contains(crate::entities::UnderlayDisplayFlags::CLIPPING)
            && underlay.clip_boundary_vertices.len() >= 2
        {
            let mut points: Vec<Vector3> = underlay
                .clip_boundary_vertices
                .iter()
                .map(|point| place_underlay_local(underlay, point.x, point.y))
                .collect();
            points.push(points[0]);
            self.emit_dedicated(&world(transform, points), entity, frame, source.clone());
        }
        if self.sheet_walk.is_some() {
            let record = self.record_id(underlay.definition_handle);
            self.diagnostic(source.handle, "Underlay", DiagnosticKind::MissingResource { kind: ResourceKind::Underlay, record });
            return;
        }
        let path = self.underlay_path(underlay);
        let Some(bytes) = self.read_resource(&path) else {
            self.scene.skipped.push(SkippedEntity {
                kind: "Underlay".to_string(),
                reason: format!("{kind} file {path} was not found"),
                source,
            });
            return;
        };
        if underlay.underlay_type == crate::entities::UnderlayType::Dgn {
            self.scene.skipped.push(SkippedEntity {
                kind: "Underlay".to_string(),
                reason: "dgn elements were not decoded".to_string(),
                source,
            });
            return;
        }
        match super::external::read_dwf(&bytes) {
            Ok(vectors) => {
                let stroke_from = self.scene.strokes.len();
                let fill_from = self.scene.fills.len();
                let glyph_from = self.scene.glyphs.len();
                let picture_from = self.scene.pictures.len();
                for stroke in vectors.strokes {
                    let points = world(
                        transform,
                        stroke
                            .into_iter()
                            .map(|(x, y)| place_underlay_local(underlay, x, y))
                            .collect(),
                    );
                    self.emit_dedicated(&points, entity, frame, source.clone());
                }
                if underlay
                    .flags
                    .contains(crate::entities::UnderlayDisplayFlags::CLIPPING)
                    && !underlay.clip_inverted
                {
                    let boundary = world(transform, underlay.world_clip_boundary())
                        .into_iter()
                        .map(|point| Vector2::new(point.x, point.y))
                        .collect::<Vec<_>>();
                    clip_recent_geometry(
                        &mut self.scene,
                        &self.patterns.elements,
                        stroke_from,
                        fill_from,
                        glyph_from,
                        picture_from,
                        (ClipSense::KeepInside, &boundary, None),
                        self.curve_samples,
                    );
                }
                apply_underlay_appearance(
                    &mut self.scene,
                    &mut self.styles,
                    stroke_from,
                    fill_from,
                    underlay,
                );
            }
            Err(reason) => {
                self.scene.skipped.push(SkippedEntity {
                    kind: "Underlay".to_string(),
                    reason: reason.to_string(),
                    source,
                });
            }
        }
    }

    fn draw_extent_edges(
        &mut self,
        min: Vector3,
        max: Vector3,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let corners = box_corners(min, max);
        for edge in box_edges(&corners) {
            self.emit_dedicated(
                &world(transform, edge.to_vec()),
                entity,
                frame,
                source.clone(),
            );
        }
    }

    fn draw_raster(
        &mut self,
        image: &crate::entities::RasterImage,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        if !image
            .flags
            .contains(crate::entities::ImageDisplayFlags::SHOW_IMAGE)
        {
            self.omit(source, "RasterImage", DiagnosticKind::Invisible, || "image display is off".into());
            return;
        }
        if self.image_frame_shows() {
            use super::raster_placement::{local_boundary, rasters_clip};

            let kept = (rasters_clip(image) && image.clip_boundary.clip_mode == crate::entities::ClipMode::Outside)
                .then(|| local_boundary(image)).flatten();
            match kept {
                Some(ring) => {
                    let points = ring.iter().chain(&ring[..1]).map(|point| {
                        transform.apply(image.insertion_point + image.u_vector * point.x + image.v_vector * point.y)
                    }).collect::<Vec<_>>();
                    self.emit_dedicated(&points, entity, frame, source.clone());
                }
                None => self.draw_image_frame(image.corners(), entity, frame, transform, source.clone()),
            }
        }
        if let Some(slab) = self.depth_slab {
            match slab.classify(super::raster_placement::shown_corners(image).map(|point| transform.apply(point))) {
                Cut::Keep => {}
                Cut::Drop => return,
                Cut::Crosses => self.substitution(source.clone(), "RasterImage", DiagnosticKind::ClipStandIn),
            }
        }
        if self.sheet_walk.is_some() {
            self.draw_bound_raster(image, transform, source);
            return;
        }
        let path = self.image_file_path(image);
        let Some(bytes) = self.read_resource(&path) else {
            self.scene.skipped.push(SkippedEntity {
                kind: "RasterImage".to_string(),
                reason: format!("image file {path} was not found"),
                source,
            });
            return;
        };
        #[cfg(feature = "render")]
        match super::bitmap::decode(&bytes) {
            Ok(mut decoded) => {
                let opacity = super::raster_placement::appearance(image).apply(decoded.pixels.as_chunks_mut::<4>().0);
                self.push_raster(image, decoded, opacity, transform, source);
            }
            Err(reason) => {
                self.scene.skipped.push(SkippedEntity {
                    kind: "RasterImage".to_string(),
                    reason: reason.to_string(),
                    source,
                });
            }
        }
        #[cfg(not(feature = "render"))]
        {
            let _ = bytes;
            self.scene.skipped.push(SkippedEntity {
                kind: "RasterImage".to_string(),
                reason: "raster image decoding requires the render feature".to_string(),
                source,
            });
        }
    }

    fn draw_bound_raster(
        &mut self,
        image: &crate::entities::RasterImage,
        transform: &Transform,
        source: EntityRef,
    ) {
        use super::raster_placement::{entity_clip, placement, rasters_clip};

        let definition = image.definition_handle.filter(|handle| !handle.is_null()).map(|handle| self.record_id(handle));
        let absent = self.record_id(Handle::NULL);
        let record = self.record_id(source.handle);
        let state = self.sheet_walk.as_mut().expect("record-bound compilation");
        if state.options.pictures == super::PictureMode::Placements {
            if !self.measuring {
                let boundary = entity_clip(image, record, transform);
                let stand_in = boundary.is_none() && rasters_clip(image);
                let clips = match boundary {
                    Some(boundary) => state.clips.iter().cloned().chain([boundary]).collect(),
                    None => std::sync::Arc::clone(&state.clips),
                };
                state.pictures.push(placement(image, definition, transform, clips));
                if stand_in {
                    self.diagnostic(source.handle, "RasterImage", DiagnosticKind::ClipStandIn);
                }
            }
            return;
        }
        let definition = definition.unwrap_or(absent);
        #[cfg(feature = "render")]
        {
            use super::raster_placement::{appearance, ImageFailure};

            let look = appearance(image);
            match state.raster_cache.pixels(definition, look, state.options.resources) {
                Ok(decoded) => self.push_raster(image, decoded, look.opacity(), transform, source),
                Err(reason) => {
                    let kind = match reason {
                        ImageFailure::Missing => DiagnosticKind::MissingResource { kind: ResourceKind::Image, record: definition },
                        ImageFailure::Unreadable => DiagnosticKind::UnreadableResource { kind: ResourceKind::Image, record: definition },
                    };
                    self.diagnostic(source.handle, "RasterImage", kind);
                }
            }
        }
        #[cfg(not(feature = "render"))]
        {
            self.diagnostic(source.handle, "RasterImage", DiagnosticKind::UnreadableResource {
                kind: ResourceKind::Image,
                record: definition,
            });
        }
    }

    fn draw_ole(
        &mut self,
        ole: &crate::entities::Ole2Frame,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let corners = ole_corners(ole.upper_left_corner, ole.lower_right_corner);
        self.draw_image_frame(corners, entity, frame, transform, source.clone());
        let Some(presentation) = ole.presentation() else {
            self.omit(source, "Ole2Frame", DiagnosticKind::Empty, || "ole frame had no picture".into());
            return;
        };
        match presentation {
            crate::entities::OlePresentation::Raster(bytes)
            | crate::entities::OlePresentation::Dib(bytes) => {
                #[cfg(feature = "render")]
                match super::bitmap::decode(&bytes) {
                    Ok(decoded) => {
                        self.push_picture(&decoded, corners, 1.0, transform, source);
                    }
                    Err(reason) => {
                        self.omit(source, "Ole2Frame", DiagnosticKind::Unsupported, || reason.into());
                    }
                }
                #[cfg(not(feature = "render"))]
                {
                    let _ = bytes;
                    self.omit(source, "Ole2Frame", DiagnosticKind::Unsupported, || "raster image decoding requires the render feature".into());
                }
            }
            crate::entities::OlePresentation::Emf(bytes) => {
                self.draw_metafile(
                    super::metafile::parse_emf(&bytes),
                    corners,
                    entity,
                    frame,
                    transform,
                    source,
                );
            }
            crate::entities::OlePresentation::Wmf(bytes) => {
                self.draw_metafile(
                    super::metafile::parse_wmf(&bytes),
                    corners,
                    entity,
                    frame,
                    transform,
                    source,
                );
            }
        }
    }

    fn draw_underlay(
        &mut self,
        underlay: &crate::entities::Underlay,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        if underlay.underlay_type != crate::entities::UnderlayType::Pdf {
            self.draw_placed_underlay(underlay, entity, frame, transform, source);
            return;
        }
        if !underlay
            .flags
            .contains(crate::entities::UnderlayDisplayFlags::ON)
        {
            self.omit(source, "Underlay", DiagnosticKind::Invisible, || "pdf underlay is off".into());
            return;
        }
        if self.sheet_walk.is_some() {
            let record = self.record_id(underlay.definition_handle);
            self.diagnostic(source.handle, "Underlay", DiagnosticKind::MissingResource { kind: ResourceKind::Underlay, record });
            return;
        }
        let path = self.underlay_path(underlay);
        let Some(bytes) = self.read_resource(&path) else {
            self.scene.skipped.push(SkippedEntity {
                kind: "Underlay".to_string(),
                reason: format!("pdf file {path} was not found"),
                source,
            });
            return;
        };
        let page = underlay_page(self.doc, underlay);
        match super::pdf_page::read_page(&bytes, page) {
            Ok(vectors) => {
                let empty = vectors.strokes.is_empty() && vectors.fills.is_empty();
                let stroke_from = self.scene.strokes.len();
                let fill_from = self.scene.fills.len();
                let glyph_from = self.scene.glyphs.len();
                let picture_from = self.scene.pictures.len();
                let map = |point: (f64, f64)| {
                    underlay_point(underlay, vectors.media_min, vectors.media_max, point)
                };
                for stroke in vectors.strokes {
                    let points = world(transform, stroke.into_iter().map(map).collect());
                    self.emit_dedicated(&points, entity, frame, source.clone());
                }
                for fill in vectors.fills {
                    let ring: Vec<Vector3> = fill.into_iter().map(map).collect();
                    let triangles = fan_triangles(&world(transform, ring));
                    self.emit_fill(&triangles, entity, frame, source.clone(), false);
                }
                let page_frame = [
                    map((vectors.media_min.0, vectors.media_min.1)),
                    map((vectors.media_max.0, vectors.media_min.1)),
                    map((vectors.media_max.0, vectors.media_max.1)),
                    map((vectors.media_min.0, vectors.media_max.1)),
                    map((vectors.media_min.0, vectors.media_min.1)),
                ];
                self.emit_dedicated(
                    &world(transform, page_frame.to_vec()),
                    entity,
                    frame,
                    source.clone(),
                );
                if underlay
                    .flags
                    .contains(crate::entities::UnderlayDisplayFlags::CLIPPING)
                    && !underlay.clip_inverted
                    && underlay.clip_boundary_vertices.len() >= 3
                {
                    let boundary = world(transform, underlay.world_clip_boundary())
                        .into_iter()
                        .map(|point| Vector2::new(point.x, point.y))
                        .collect::<Vec<_>>();
                    clip_recent_geometry(
                        &mut self.scene,
                        &self.patterns.elements,
                        stroke_from,
                        fill_from,
                        glyph_from,
                        picture_from,
                        (ClipSense::KeepInside, &boundary, None),
                        self.curve_samples,
                    );
                }
                apply_underlay_appearance(
                    &mut self.scene,
                    &mut self.styles,
                    stroke_from,
                    fill_from,
                    underlay,
                );
                if empty {
                    self.scene.skipped.push(SkippedEntity {
                        kind: "Underlay".to_string(),
                        reason: "pdf page had no supported path operators".to_string(),
                        source,
                    });
                }
            }
            Err(reason) => {
                self.scene.skipped.push(SkippedEntity {
                    kind: "Underlay".to_string(),
                    reason: reason.to_string(),
                    source,
                });
            }
        }
    }

    fn draw_arc_text(
        &mut self,
        data: &crate::entities::ArcAlignedTextData,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let style_name = if data.style_name.is_empty() {
            "Standard"
        } else {
            data.style_name.as_str()
        };
        let (advances, above) = {
            let Some(face) = self.font_for(style_name) else {
                self.scene.skipped.push(SkippedEntity {
                    kind: "ArcAlignedText".to_string(),
                    reason: format!("font for style {style_name} was not found"),
                    source,
                });
                return;
            };
            match face {
                FaceFont::Shape { font, .. } => (
                    data.text
                        .chars()
                        .map(|ch| font.glyph_for_char(ch).1)
                        .collect::<Vec<_>>(),
                    font.above(),
                ),
                FaceFont::TrueType(font) => {
                    #[cfg(feature = "render")]
                    let advances = {
                        let font = font.clone();
                        self.ttf_font(&font)
                            .map(|font| {
                                data.text
                                    .chars()
                                    .map(|ch| font.metrics(ch, 1.0).advance_width as f64)
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_else(|| vec![0.5; data.text.chars().count()])
                    };
                    #[cfg(not(feature = "render"))]
                    let advances = {
                        let _ = font;
                        vec![0.5; data.text.chars().count()]
                    };
                    (advances, 1.0)
                }
            }
        };
        let unit = if data.text_size > 0.0 && above > 0.0 {
            data.text_size / above
        } else {
            data.text_size.abs().max(1.0)
        };
        let widths: Vec<f64> = advances
            .iter()
            .map(|advance| advance * unit * data.x_scale.abs().max(1e-6) + data.character_spacing)
            .collect();
        let anchors = arc_anchors(
            data.center,
            data.radius + data.offset_from_arc,
            data.start_angle,
            &widths,
            data.reverse,
        );
        for (ch, anchor) in data.text.chars().zip(anchors) {
            let text = ch.to_string();
            self.draw_label(
                &super::text_draw::GlyphLabel {
                    text: &text,
                    shape_number: None,
                    insertion: anchor.position,
                    alignment: anchor.position,
                    use_alignment: false,
                    height: data.text_size.abs().max(1e-6),
                    rotation: anchor.rotation,
                    width_factor: data.x_scale.abs().max(1e-6),
                    oblique: 0.0,
                    horizontal: 0,
                    vertical: 0,
                    normal: data.normal,
                    backward: false,
                    upside_down: false,
                    lines: &[],
                },
                style_name,
                entity,
                frame,
                transform,
                source.clone(),
            );
        }
    }

    fn draw_remote_text(
        &mut self,
        data: &crate::entities::RemoteTextData,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let style_name = if data.style_name.is_empty() {
            "Standard"
        } else {
            data.style_name.as_str()
        };
        self.draw_label(
            &super::text_draw::GlyphLabel {
                text: &data.text,
                shape_number: None,
                insertion: data.position,
                alignment: data.position,
                use_alignment: false,
                height: data.height.abs().max(1e-6),
                rotation: data.rotation,
                width_factor: 1.0,
                oblique: 0.0,
                horizontal: 0,
                vertical: 0,
                normal: data.normal,
                backward: false,
                upside_down: false,
                lines: &[],
            },
            style_name,
            entity,
            frame,
            transform,
            source,
        );
    }

    fn draw_geo_marker(
        &mut self,
        data: &crate::entities::GeoPositionMarkerData,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let radius = if data.radius > 1e-9 { data.radius } else { 1.0 };
        let circle = crate::entities::Circle::from_coords(
            data.position.x,
            data.position.y,
            data.position.z,
            radius,
        );
        self.emit_analytic(
            &[transform_curve(transform, circle_curve(&circle))],
            &world(transform, circle_points(&circle)),
            entity,
            frame,
            source.clone(),
        );
        if data.landing_gap.abs() > 1e-9 {
            self.emit_dedicated(
                &world(
                    transform,
                    vec![
                        data.position,
                        data.position + Vector3::new(0.0, 0.0, -data.landing_gap),
                    ],
                ),
                entity,
                frame,
                source.clone(),
            );
        }
        if data.mtext_visible {
            if let Some(mtext) = &data.embedded_mtext {
                let mut mtext = mtext.clone();
                if self.defer_text() {
                    mtext.common.clone_from(entity.common());
                    self.push_paragraph(&mtext, entity, frame, transform);
                } else {
                    let mtext = EntityType::MText(Box::new(mtext));
                    self.draw_inner(&mtext, frame, transform, &source.insert_path);
                }
            }
        }
    }

    fn draw_metafile(
        &mut self,
        picture: Option<super::metafile::MetaPicture>,
        corners: [Vector3; 4],
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let Some(picture) = picture else {
            self.omit(source, "Ole2Frame", DiagnosticKind::Unsupported, || "metafile was not recognized".into());
            return;
        };
        if picture.strokes.is_empty() && picture.fills.is_empty() {
            self.omit(source, "Ole2Frame", DiagnosticKind::Unsupported, || "metafile had no supported records".into());
            return;
        }
        let map = |point: (f64, f64)| meta_point(picture.bounds, corners, point);
        for stroke in picture.strokes {
            self.emit_dedicated(
                &world(transform, stroke.into_iter().map(map).collect()),
                entity,
                frame,
                source.clone(),
            );
        }
        for fill in picture.fills {
            let ring: Vec<Vector3> = fill.into_iter().map(map).collect();
            self.emit_fill(
                &fan_triangles(&world(transform, ring)),
                entity,
                frame,
                source.clone(),
                false,
            );
        }
    }

    fn image_frame_shows(&self) -> bool {
        if !self.sheet && !self.skip_non_plot_layers {
            return true;
        }
        let mode = self.look().display.objects.values().find_map(|object| match object {
            crate::objects::ObjectType::RasterVariables(settings) => Some(settings.display_image_frame),
            _ => None,
        }).unwrap_or(1);
        frame_shows(mode, self.sheet || self.skip_non_plot_layers)
    }

    fn draw_image_frame(
        &mut self,
        corners: [Vector3; 4],
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let mut points = corners.to_vec();
        points.push(corners[0]);
        self.emit_dedicated(&world(transform, points), entity, frame, source);
    }

    #[cfg(feature = "render")]
    fn push_raster(
        &mut self,
        image: &crate::entities::RasterImage,
        decoded: super::bitmap::RgbaImage,
        opacity: f32,
        transform: &Transform,
        source: EntityRef,
    ) {
        let clipped = image.clipping_enabled
            && image
                .flags
                .contains(crate::entities::ImageDisplayFlags::USE_CLIPPING_BOUNDARY)
            && image.clip_boundary.vertices.len() >= 2;
        let uncut = || quad_triangles(image.corners(), image.size.x as f32, image.size.y as f32);
        let (triangles, uvs) = if !clipped {
            uncut()
        } else if self.sheet_walk.is_none() {
            clip_triangles(image)
        } else if let Some(boundary) = super::raster_placement::local_boundary(image) {
            bound_raster_triangles(image, &boundary)
        } else {
            self.diagnostic(source.handle, "RasterImage", DiagnosticKind::ClipStandIn);
            uncut()
        };
        if triangles.is_empty() {
            return;
        }
        self.scene.pictures.push(super::scene::Picture {
            triangles: world(transform, triangles),
            uvs,
            rgba: decoded.pixels,
            width: decoded.width,
            height: decoded.height,
            opacity,
            source,
            order: 0,
        });
    }

    #[cfg(feature = "render")]
    fn push_picture(
        &mut self,
        decoded: &super::bitmap::RgbaImage,
        corners: [Vector3; 4],
        opacity: f32,
        transform: &Transform,
        source: EntityRef,
    ) {
        if let Some(slab) = self.depth_slab {
            match slab.classify(corners.map(|point| transform.apply(point))) {
                Cut::Keep => {}
                Cut::Drop => return,
                Cut::Crosses => {
                    let kind = self.doc.get_entity(source.handle).map_or("Picture", kind_of);
                    self.substitution(source.clone(), kind, DiagnosticKind::ClipStandIn);
                }
            }
        }
        let (triangles, uvs) = quad_triangles(corners, decoded.width as f32, decoded.height as f32);
        self.scene.pictures.push(super::scene::Picture {
            triangles: world(transform, triangles),
            uvs,
            rgba: decoded.pixels.clone(),
            width: decoded.width,
            height: decoded.height,
            opacity,
            source,
            order: 0,
        });
    }

    fn image_file_path(&self, image: &crate::entities::RasterImage) -> String {
        if !image.file_path.is_empty() {
            return image.file_path.clone();
        }
        image
            .definition_handle
            .and_then(|handle| self.doc.objects.get(&handle))
            .and_then(|object| match object {
                crate::objects::ObjectType::ImageDefinition(definition) => {
                    Some(definition.file_name.clone())
                }
                _ => None,
            })
            .unwrap_or_default()
    }

    fn underlay_path(&self, underlay: &crate::entities::Underlay) -> String {
        self.doc
            .objects
            .get(&underlay.definition_handle)
            .and_then(|object| match object {
                crate::objects::ObjectType::UnderlayDefinition(definition) => {
                    Some(definition.file_path.clone())
                }
                _ => None,
            })
            .unwrap_or_default()
    }

    fn read_resource(&self, path: &str) -> Option<Vec<u8>> {
        if path.is_empty() || self.sheet_walk.is_some() {
            return None;
        }
        let direct = std::path::Path::new(path);
        if direct.is_file() {
            return std::fs::read(direct).ok();
        }
        for dir in self.resource_dirs {
            let candidate = dir.join(direct);
            if candidate.is_file() {
                return std::fs::read(candidate).ok();
            }
            if let Some(name) = direct.file_name() {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return std::fs::read(candidate).ok();
                }
            }
        }
        None
    }

    /// MPOLYGON: the loops translated by the offset vector, the fill in the
    /// fill colour (a monochrome gradient gives its first colour) drawn as a
    /// plain hatch, the edges of every loop (invalid loops included) in the
    /// entity's colour and linetype. `POLYDISPLAY` 1 shows the fill only, 2
    /// the edges only.
    fn draw_mpolygon(
        &mut self,
        hatch: &crate::entities::Hatch,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: EntityRef,
    ) {
        let display = self
            .doc
            .drawing_variable("POLYDISPLAY")
            .and_then(|value| value.trim().parse::<i32>().ok());
        let offset = hatch.mpolygon_x_direction;
        let mut placed = hatch.clone();
        placed.is_mpolygon = false;
        for path in placed.paths.iter_mut().chain(placed.mpolygon_invalid_loops.iter_mut()) {
            translate_boundary(path, offset);
        }
        if display != Some(2) {
            let mut fill = placed.clone();
            fill.mpolygon_invalid_loops.clear();
            fill.common.color = match fill.gradient_color.colors.first() {
                Some(first) if fill.gradient_color.enabled => first.color,
                _ => hatch.mpolygon_hatch_color,
            };
            fill.gradient_color.enabled = false;
            // A loop that crosses itself (a bow tie) fills each of its lobes:
            // the loops are cut at their crossings, then filled even-odd.
            let rings: Vec<Vec<Vector2>> = fill
                .paths
                .iter()
                .map(|path| {
                    super::curves::path_ring(&fill, path)
                        .into_iter()
                        .map(|point| Vector2::new(point.x, point.y))
                        .collect::<Vec<_>>()
                })
                .flat_map(|ring| split_self_crossings(&ring, 0))
                .filter(|ring| ring.len() >= 3)
                .collect();
            fill.paths = rings
                .into_iter()
                .map(|ring| {
                    let mut path = crate::entities::BoundaryPath::new();
                    let mut edge = crate::entities::PolylineEdge::new(ring, true);
                    edge.is_closed = true;
                    path.add_edge(crate::entities::BoundaryEdge::Polyline(edge));
                    path
                })
                .collect();
            fill.style = crate::entities::HatchStyleType::Normal;
            // The pattern of a patterned MPOLYGON has no linetype.
            fill.common.linetype = "Continuous".to_string();
            fill.common.linetype_handle = None;
            if fill.pattern.name.trim().eq_ignore_ascii_case("SOLID") {
                fill.is_solid = true;
            }
            self.draw_inner(
                &EntityType::Hatch(Box::new(fill)),
                frame,
                transform,
                &source.insert_path,
            );
        }
        if display != Some(1) {
            self.emit_hatch_boundary(&placed, entity, frame, transform, &source);
            if !placed.mpolygon_invalid_loops.is_empty() {
                let mut invalid = placed.clone();
                invalid.paths = std::mem::take(&mut invalid.mpolygon_invalid_loops);
                self.emit_hatch_boundary(&invalid, entity, frame, transform, &source);
            }
        }
    }

    /// The boundary paths of `hatch`, as strokes.
    fn emit_hatch_boundary(
        &mut self,
        hatch: &crate::entities::Hatch,
        entity: &EntityType,
        frame: &Frame,
        transform: &Transform,
        source: &EntityRef,
    ) {
        for path in &hatch.paths {
            let mut curves: Vec<Curve> = boundary_curves(hatch, path)
                .into_iter()
                .map(|curve| transform_curve(transform, curve))
                .collect();
            let mut points = world(
                transform,
                super::curves::path_ring(hatch, path)
                    .into_iter()
                    .map(|point| super::curves::to_world(hatch, point))
                    .collect(),
            );
            if points.len() >= 2 {
                points.push(points[0]);
            }
            let curved = curves
                .iter()
                .any(|curve| !matches!(curve, Curve::Line { .. }));
            if curved {
                close_curve_gap(&mut curves);
                self.emit_analytic(&curves, &points, entity, frame, source.clone());
            } else if points.len() >= 2 {
                self.emit_dedicated(&points, entity, frame, source.clone());
            }
        }
    }

    fn fallback(&mut self, entity: &EntityType, frame: &Frame, source: EntityRef) {
        let bounds = entity.as_entity().bounding_box();
        let local_corners = box_corners(bounds.min, bounds.max);
        let corners =
            std::array::from_fn(|index| self.active_transform.apply(local_corners[index]));
        let style = self.styles.share(resolve_style(
            self.look(),
            entity.common(),
            frame,
            &self.visual,
            self.sheet,
            self.plot_weight_scale,
        ));
        for edge in box_edges(&corners) {
            self.scene.strokes.push(Stroke {
                points: edge.to_vec(),
                closed: false,
                dot: false,
                style: std::sync::Arc::clone(&style),
                source: source.clone(),
                path: DrawPath::Fallback,
                curves: Vec::new(),
                pattern: None,
                order: 0,
            });
        }
        self.substitution(source, kind_of(entity), DiagnosticKind::ExtentsStandIn);
    }
}

/// The start and the end of one edge of a hatch boundary.
fn edge_ends(hatch: &crate::entities::Hatch, edge: &crate::entities::BoundaryEdge) -> Option<(Vector3, Vector3)> {
    if let crate::entities::BoundaryEdge::Line(line) = edge {
        return Some((Vector3::new(line.start.x, line.start.y, 0.0), Vector3::new(line.end.x, line.end.y, 0.0)));
    }
    let mut one = crate::entities::BoundaryPath::with_flags(crate::entities::BoundaryPathFlags::DEFAULT);
    one.edges.push(edge.clone());
    let ring = super::curves::path_ring(hatch, &one);
    Some((*ring.first()?, *ring.last()?))
}

/// The order in which edges with these ends go on from each other, and which
/// are walked from their end, as only those marked in `turns` can be. `None`
/// where they are stored that way, chain after chain.
pub(super) fn edge_order(ends: &[(Vector2, Vector2)], turns: &[bool]) -> Option<Vec<(usize, bool)>> {
    let extent = Bounds::from_points(ends.iter().flat_map(|(a, b)| [*a, *b]));
    // A break is a jump large beside the path, not the rounding between two
    // edges that meet.
    let slack = (extent.high - extent.low).length() * 1e-3;
    if !(slack > 0.0 && slack.is_finite()) {
        return None;
    }
    let apart = |a: Vector2, b: Vector2| (b - a).length();
    // A chain that has come back to where it began is whole, and the next
    // edge begins another wherever it lies.
    let (mut start, mut away, mut jumps) = (ends[0].0, 0.0_f64, false);
    for pair in ends.windows(2) {
        let (at, next) = (pair[0].1, pair[1].0);
        away = away.max(apart(start, at));
        if apart(at, next) > slack {
            let closed = at == start || (away > slack && apart(at, start) <= slack);
            if !closed {
                jumps = true;
                break;
            }
            (start, away) = (next, 0.0);
        }
    }
    if !jumps {
        return None;
    }

    // Ends by cells as wide as the slack: what meets is in one or beside it.
    let cell = |p: Vector2| (((p.x - extent.low.x) / slack).floor() as i64, ((p.y - extent.low.y) / slack).floor() as i64);
    let mut cells: HashMap<(i64, i64), Vec<(usize, bool)>> = HashMap::new();
    for (edge, (from, to)) in ends.iter().enumerate().skip(1) {
        cells.entry(cell(*from)).or_default().push((edge, false));
        if turns[edge] {
            cells.entry(cell(*to)).or_default().push((edge, true));
        }
    }
    let end_of = |(edge, back): (usize, bool)| if back { ends[edge].1 } else { ends[edge].0 };
    let mut used = vec![false; ends.len()];
    used[0] = true;
    let mut order = vec![(0, false)];
    let (mut start, mut at, mut stored) = (ends[0].0, ends[0].1, 1);
    // Over a gap every edge is looked at, as long as that is not too many.
    let mut looks = ends.len().saturating_mul(64);
    while order.len() < ends.len() {
        let nearest = |found: Option<(f64, usize, bool)>, one: (usize, bool)| {
            let distance = apart(at, end_of(one));
            match found {
                Some(best) if (best.0, best.1) <= (distance, one.0) => Some(best),
                _ => Some((distance, one.0, one.1)),
            }
        };
        let (x, y) = cell(at);
        let mut near = None;
        for key in (-1..=1).flat_map(|i| (-1..=1).map(move |j| (x + i, y + j))) {
            if let Some(there) = cells.get_mut(&key) {
                there.retain(|(edge, _)| !used[*edge]);
                near = there.iter().copied().fold(near, nearest);
            }
        }
        let near = near.filter(|(distance, ..)| *distance <= slack);
        while used[stored] {
            stored += 1;
        }
        let home = apart(at, start);
        let (edge, back, fresh) = if home <= slack && near.is_none_or(|(distance, ..)| home <= distance) {
            (stored, false, true)
        } else if let Some((_, edge, back)) = near {
            (edge, back, false)
        } else if let Some(rest) = looks.checked_sub(ends.len()) {
            looks = rest;
            (stored..ends.len()).filter(|edge| !used[*edge])
                .flat_map(|edge| std::iter::once((edge, false)).chain(turns[edge].then_some((edge, true))))
                .fold(None, nearest).map_or((stored, false, false), |(_, edge, back)| (edge, back, false))
        } else {
            (stored, false, false)
        };
        used[edge] = true;
        order.push((edge, back));
        at = if back { ends[edge].0 } else { ends[edge].1 };
        if fresh {
            start = ends[edge].0;
        }
    }
    order.iter().enumerate().any(|(index, one)| *one != (index, false)).then_some(order)
}

/// AutoCAD fills a loop whose edges are stored out of order as if they were
/// in order. Such a loop comes back with each edge after the one it goes on
/// from; over a gap the nearest edge follows.
fn chain_edges(hatch: &crate::entities::Hatch) -> std::borrow::Cow<'_, crate::entities::Hatch> {
    use crate::entities::BoundaryEdge;

    let mut ordered = std::borrow::Cow::Borrowed(hatch);
    for (index, path) in hatch.paths.iter().enumerate() {
        if path.edges.len() < 2 || path.edges.iter().any(|edge| matches!(edge, BoundaryEdge::Polyline(_))) {
            continue;
        }
        let Some(ends) = path.edges.iter().map(|edge| edge_ends(hatch, edge)).collect::<Option<Vec<_>>>() else {
            continue;
        };
        let ends: Vec<_> = ends.into_iter().map(|(a, b)| (xy(a), xy(b))).collect();
        let turns: Vec<_> = path.edges.iter().map(|edge| matches!(edge, BoundaryEdge::Line(_))).collect();
        let Some(chain) = edge_order(&ends, &turns) else { continue; };
        ordered.to_mut().paths[index].edges = chain.into_iter().map(|(edge, back)| match &path.edges[edge] {
            BoundaryEdge::Line(line) if back => BoundaryEdge::Line(crate::entities::LineEdge { start: line.end, end: line.start }),
            edge => edge.clone(),
        }).collect();
    }
    ordered
}

/// A path flagged "not closed" can hold several chains of edges, each missing its closing side (a footpath either side
/// of a road, say). BricsCAD closes each chain on itself; read as one loop they would be joined across the gap. Such a
/// path comes back as one path per chain.
fn close_open_chains(hatch: &crate::entities::Hatch) -> std::borrow::Cow<'_, crate::entities::Hatch> {
    use crate::entities::{BoundaryEdge, BoundaryPath};
    let open = |path: &BoundaryPath| {
        path.flags.is_not_closed() && path.edges.iter().all(|edge| !matches!(edge, BoundaryEdge::Polyline(_)))
    };
    if !hatch.paths.iter().any(open) {
        return std::borrow::Cow::Borrowed(hatch);
    }
    let ends = |edge: &BoundaryEdge| edge_ends(hatch, edge);
    let mut paths = Vec::with_capacity(hatch.paths.len());
    for path in &hatch.paths {
        if !open(path) {
            paths.push(path.clone());
            continue;
        }
        let points: Vec<_> = path.edges.iter().map(ends).collect();
        // A break is a jump large beside the path itself, not the rounding between two edges that meet.
        let (mut low, mut high) = ((f64::MAX, f64::MAX), (f64::MIN, f64::MIN));
        for (start, end) in points.iter().flatten() {
            for p in [start, end] {
                low = (low.0.min(p.x), low.1.min(p.y));
                high = (high.0.max(p.x), high.1.max(p.y));
            }
        }
        let slack = (high.0 - low.0).hypot(high.1 - low.1) * 1e-3;
        // Edges that touch, in whatever order and direction they are stored,
        // are one chain; only chains apart from each other are separate.
        let touch = |a: (Vector3, Vector3), b: (Vector3, Vector3)| {
            [a.0, a.1]
                .iter()
                .any(|p| [b.0, b.1].iter().any(|q| (p.x - q.x).hypot(p.y - q.y) <= slack))
        };
        let mut chain_of: Vec<usize> = (0..points.len()).collect();
        for i in 0..points.len() {
            for j in 0..i {
                if let (Some(a), Some(b)) = (points[i], points[j]) {
                    let (from, to) = (chain_of[i], chain_of[j]);
                    if from != to && touch(a, b) {
                        for chain in &mut chain_of {
                            if *chain == from {
                                *chain = to;
                            }
                        }
                    }
                }
            }
        }
        // An edge with no ends of its own stays with the one before it.
        for i in 1..points.len() {
            if points[i].is_none() {
                chain_of[i] = chain_of[i - 1];
            }
        }
        let mut seen: Vec<usize> = Vec::new();
        for &id in &chain_of {
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
            let mut chain = BoundaryPath::with_flags(path.flags);
            for (edge, &of) in path.edges.iter().zip(&chain_of) {
                if of == id {
                    chain.edges.push(edge.clone());
                }
            }
            paths.push(chain);
        }
    }
    let mut split = hatch.clone();
    split.paths = paths;
    std::borrow::Cow::Owned(split)
}

/// Whether `hatch` has a definition line its explode can draw (the lines
/// [`explode_hatch_bounded`](crate::entities::modification::explode::explode_hatch_bounded)
/// does not skip).
fn has_drawable_pattern_line(hatch: &crate::entities::Hatch) -> bool {
    hatch.pattern.lines.iter().any(|line| {
        line.angle.is_finite()
            && line.base_point.x.is_finite()
            && line.base_point.y.is_finite()
            && line.offset.x.is_finite()
            && line.offset.y.is_finite()
    })
}

#[derive(Clone, Copy)]
struct DepthSlab {
    origin: Vector3,
    axis: Vector3,
    bounds: [f64; 2],
}

impl DepthSlab {
    fn new(viewport: &crate::entities::Viewport, to_paper: &Transform, direction: Vector3) -> Option<Self> {
        if !viewport.status.front_clipping && !viewport.status.back_clipping {
            return None;
        }
        let m = &to_paper.matrix.m;
        // Invert the directions alone: no scale of a drawing is singular.
        let size = m[..3].iter().flat_map(|row| &row[..3]).fold(0.0_f64, |size, value| size.max(value.abs()));
        if !(size > 0.0 && size.is_finite()) {
            return None;
        }
        let row = |i: usize| [m[i][0] / size, m[i][1] / size, m[i][2] / size];
        let inverse = Matrix3::from_rows(row(0), row(1), row(2)).inverse()?;
        let axis = inverse.transpose() * direction * (1.0 / size);
        Some(Self {
            origin: to_paper.apply(viewport.view_target),
            axis,
            bounds: [
                if viewport.status.back_clipping { viewport.back_clip_z } else { f64::NEG_INFINITY },
                if viewport.status.front_clipping { viewport.front_clip_z } else { f64::INFINITY },
            ],
        })
    }

    fn depth(self, point: Vector3) -> f64 {
        (point - self.origin).dot(&self.axis)
    }

    fn classify(self, points: impl IntoIterator<Item = Vector3>) -> Cut {
        let (min, max) = points.into_iter().map(|point| self.depth(point)).fold(
            (f64::INFINITY, f64::NEG_INFINITY),
            |(min, max), value| (min.min(value), max.max(value)),
        );
        self.classify_range(min, max)
    }

    fn classify_range(self, min: f64, max: f64) -> Cut {
        if max < self.bounds[0] || min > self.bounds[1] {
            Cut::Drop
        } else if min < self.bounds[0] || max > self.bounds[1] {
            Cut::Crosses
        } else {
            Cut::Keep
        }
    }

    /// Where a text stands that reaches at most `reach` along its `axes`,
    /// either way from `origin`. It is not laid out yet, so the reach is an
    /// upper bound, and a tilted text near a plane counts as crossing it.
    fn text_plane(self, origin: Vector3, axes: [Vector3; 2], reach: [f64; 2]) -> Cut {
        let [x, y] = [0, 1].map(|i| {
            let tilt = self.axis.dot(&axes[i]).abs();
            if tilt > 1e-12 * self.axis.length() * axes[i].length() { tilt * reach[i] } else { 0.0 }
        });
        self.classify_range(self.depth(origin) - x - y, self.depth(origin) + x + y)
    }
}

fn clip_stroke_depth(
    strokes: &mut Vec<Stroke>, patterns: &[Vec<f64>], stroke_from: usize,
    slab: DepthSlab, curve_samples: bool,
) {
    let depth = |point| slab.depth(point);
    let visible = |point| (slab.bounds[0]..=slab.bounds[1]).contains(&depth(point));
    for stroke in strokes.split_off(stroke_from) {
        if stroke.curves.iter().all(|curve| matches!(curve, Curve::Line { .. })) {
            if stroke.points.iter().copied().all(visible) {
                strokes.push(stroke);
            } else if !stroke.dot {
                clip_linear_stroke(strokes, &stroke, patterns, |a, b, keep| {
                    if let Some((start, end)) = super::curves::depth_interval(depth(a), depth(b), slab.bounds) {
                        let at = |t| if t == 1.0 { b } else { a + (b - a) * t };
                        keep(at(start), at(end));
                    }
                });
            }
        } else {
            let pieces = super::curves::clip_curves_to_depth(&stroke.curves, depth, slab.bounds, stroke.pattern.is_some());
            if pieces.iter().map(|(curve, _)| curve).eq(&stroke.curves) {
                strokes.push(stroke);
            } else {
                emit_clipped_curves(strokes, &stroke, patterns, pieces, curve_samples);
            }
        }
    }
}

/// Pattern of a curve of `length` kept whole, or `None` when `fit_runs`
/// would not draw `elements` as dashes (too dense, no period, too short):
/// such a curve is emitted as in `Cut` mode.
fn whole_pattern(
    patterns: Option<&mut PatternTable>,
    length: f64,
    elements: &[f64],
    closed: bool,
) -> Option<Box<StrokePattern>> {
    let patterns = patterns?;
    let (stretch, phase) = fit_periodic(length, elements, closed)?;
    Some(Box::new(StrokePattern {
        pattern: patterns.intern(elements),
        stretch,
        phase,
    }))
}

fn chain_is_closed(points: &[Vector3]) -> bool {
    points.first().zip(points.last()).is_some_and(|(first, last)| (*first - *last).length_squared() < 1e-18)
}

/// Returns the vertices of the dashes it emitted (0 for a continuous chain).
///
/// With `patterns`, a curve whose pattern can be drawn stays one stroke that
/// carries it ([`LinetypeMode::Pattern`](super::LinetypeMode::Pattern)).
fn emit_chain(
    strokes: &mut Vec<Stroke>,
    points: &[Vector3],
    elements: &[f64],
    style: std::sync::Arc<super::scene::Style>,
    source: EntityRef,
    path: DrawPath,
    patterns: Option<&mut PatternTable>,
) -> usize {
    if points.len() < 2 {
        return 0;
    }
    let length = polyline_length(points);
    if length <= 1e-12 {
        return 0;
    }
    let patterned = elements.iter().any(|element| element.abs() > 1e-12);
    let closed = patterned && chain_is_closed(points);
    let pattern = whole_pattern(patterns, length, elements, closed);
    if !patterned || pattern.is_some() {
        strokes.push(Stroke {
            points: points.to_vec(),
            closed: false,
            dot: false,
            style,
            source,
            path,
            curves: Vec::new(),
            pattern,
            order: 0,
        });
        return 0;
    }
    let before = strokes.len();
    let runs = fit_runs(length, elements, closed);
    for piece in runs_on_segments(points, &runs) {
        let (points, dot) = match piece {
            SegmentPiece::Dash { start, end, .. } => (vec![start, end], false),
            SegmentPiece::Dot(point) => (vec![point, point], true),
        };
        strokes.push(Stroke {
            points,
            closed: false,
            dot,
            style: std::sync::Arc::clone(&style),
            source: source.clone(),
            path,
            curves: Vec::new(),
            pattern: None,
            order: 0,
        });
    }
    strokes[before..].iter().map(|stroke| stroke.points.len()).sum()
}

/// Returns the vertices of the dashes it emitted (0 for a continuous chain).
/// `patterns` as for [`emit_chain`].
///
/// Without `curve_samples`, a stroke with curves keeps only their ends.
#[expect(clippy::too_many_arguments, reason = "the curves, their samples and their drawing settings come from different sources")]
fn emit_curve_chain(
    strokes: &mut Vec<Stroke>,
    curves: &[Curve],
    samples: &[Vector3],
    elements: &[f64],
    style: std::sync::Arc<super::scene::Style>,
    source: EntityRef,
    path: DrawPath,
    (curve_samples, seam_ends): (bool, bool),
    patterns: Option<&mut PatternTable>,
) -> usize {
    if curves.is_empty() {
        return emit_chain(strokes, samples, elements, style, source, path, patterns);
    }
    let length = path_length(curves);
    if length <= 1e-12 {
        return 0;
    }
    let patterned = elements.iter().any(|element| element.abs() > 1e-12);
    let closed = patterned && !seam_ends && super::curves::path_is_closed(curves);
    let pattern = whole_pattern(patterns, length, elements, closed);
    if !patterned || pattern.is_some() {
        let points = if !curve_samples {
            curve_ends(curves)
        } else if samples.len() >= 2 {
            samples.to_vec()
        } else {
            curves
                .iter()
                .flat_map(|curve| sample_curve(curve, 8))
                .collect()
        };
        strokes.push(Stroke {
            points,
            closed: false,
            dot: false,
            style,
            source,
            path,
            curves: curves.to_vec(),
            pattern,
            order: 0,
        });
        return 0;
    }
    let before = strokes.len();
    for run in &fit_runs(length, elements, closed) {
        match *run {
            Run::Dash { start, end } => {
                let pieces = extract_range(curves, start, end);
                if pieces.is_empty() {
                    continue;
                }
                let points = if curve_samples {
                    pieces
                        .iter()
                        .flat_map(|curve| sample_curve(curve, 8))
                        .collect()
                } else {
                    curve_ends(&pieces)
                };
                strokes.push(Stroke {
                    points,
                    closed: false,
                    dot: false,
                    style: std::sync::Arc::clone(&style),
                    source: source.clone(),
                    path,
                    curves: pieces,
                    pattern: None,
                    order: 0,
                });
            }
            Run::Dot { at } => {
                if let Some(point) = point_at_distance(curves, at) {
                    strokes.push(Stroke {
                        points: vec![point, point],
                        closed: false,
                        dot: true,
                        style: std::sync::Arc::clone(&style),
                        source: source.clone(),
                        path,
                        curves: Vec::new(),
                        pattern: None,
                        order: 0,
                    });
                }
            }
        }
    }
    strokes[before..].iter().map(|stroke| stroke.points.len()).sum()
}

fn sort_table<'a>(
    doc: &'a CadDocument,
    record: &crate::tables::BlockRecord,
    by_owner: &HashMap<Handle, &'a crate::objects::SortEntitiesTable>,
) -> Option<&'a crate::objects::SortEntitiesTable> {
    if let Some(entity) = doc.get_entity(record.block_entity_handle) {
        if let Some(dictionary) = entity.common().xdictionary_handle {
            if let Some(crate::objects::ObjectType::Dictionary(dictionary)) =
                doc.objects.get(&dictionary)
            {
                if let Some((_, handle)) = dictionary.entries.iter().find(|(name, _)| {
                    name.eq_ignore_ascii_case(crate::objects::SortEntitiesTable::DICTIONARY_KEY)
                }) {
                    if let Some(crate::objects::ObjectType::SortEntitiesTable(table)) =
                        doc.objects.get(handle)
                    {
                        return Some(table);
                    }
                }
            }
        }
    }
    by_owner.get(&record.handle).copied()
}

/// The sort entities table of each owner: the one with the lowest handle,
/// should a block have two, so every run draws it in the same order.
fn sort_tables_by_owner(doc: &CadDocument) -> HashMap<Handle, &crate::objects::SortEntitiesTable> {
    let mut found: Vec<_> = doc
        .objects
        .iter()
        .filter_map(|(handle, object)| match object {
            crate::objects::ObjectType::SortEntitiesTable(table) => Some((*handle, table)),
            _ => None,
        })
        .collect();
    found.sort_unstable_by_key(|(handle, _)| *handle);
    let mut tables = HashMap::new();
    for (_, table) in found {
        tables.entry(table.block_owner_handle).or_insert(table);
    }
    tables
}

/// Apply an entity/insert transform to an analytic surface descriptor.
/// Returns `None` for a non-similarity transform, where a sphere or torus
/// would become a general quadric the analytic shader cannot evaluate.
fn transform_surface(
    transform: &Transform,
    surface: &super::scene::CurvedSurface,
) -> Option<super::scene::CurvedSurface> {
    let m = &transform.matrix.m;
    let columns = [
        Vector3::new(m[0][0], m[1][0], m[2][0]),
        Vector3::new(m[0][1], m[1][1], m[2][1]),
        Vector3::new(m[0][2], m[1][2], m[2][2]),
    ];
    let lengths = [
        columns[0].length(),
        columns[1].length(),
        columns[2].length(),
    ];
    let scale = lengths[0];
    if scale <= 1e-12
        || (lengths[1] - scale).abs() > scale * 1e-6
        || (lengths[2] - scale).abs() > scale * 1e-6
    {
        return None;
    }
    let tolerance = scale * scale * 1e-6;
    if columns[0].dot(&columns[1]).abs() > tolerance
        || columns[0].dot(&columns[2]).abs() > tolerance
        || columns[1].dot(&columns[2]).abs() > tolerance
    {
        return None;
    }
    Some(match surface {
        super::scene::CurvedSurface::Sphere {
            center,
            radius,
            flip,
        } => super::scene::CurvedSurface::Sphere {
            center: transform.apply(*center),
            radius: radius * scale,
            flip: *flip,
        },
        super::scene::CurvedSurface::Torus {
            center,
            axis,
            east,
            north: _,
            major,
            minor,
            flip,
        } => {
            let axis = transform.apply_rotation(*axis).normalize();
            let east = transform.apply_rotation(*east).normalize();
            let north = axis.cross(&east).normalize();
            super::scene::CurvedSurface::Torus {
                center: transform.apply(*center),
                axis,
                east,
                north,
                major: major * scale,
                minor: minor * scale,
                flip: *flip,
            }
        }
    })
}

fn transform_normals(transform: &Transform, normals: &[Vector3]) -> Vec<Vector3> {
    let linear = Matrix3::from_rows(
        [
            transform.matrix.m[0][0],
            transform.matrix.m[0][1],
            transform.matrix.m[0][2],
        ],
        [
            transform.matrix.m[1][0],
            transform.matrix.m[1][1],
            transform.matrix.m[1][2],
        ],
        [
            transform.matrix.m[2][0],
            transform.matrix.m[2][1],
            transform.matrix.m[2][2],
        ],
    );
    let normal_matrix = linear.inverse().map(|matrix| matrix.transpose());
    let winding_sign = if linear.determinant() < 0.0 {
        -1.0
    } else {
        1.0
    };
    normals
        .iter()
        .map(|normal| {
            let turned = normal_matrix
                .as_ref()
                .map(|matrix| (*matrix * *normal) * winding_sign)
                .unwrap_or_else(|| transform.apply_rotation(*normal) * winding_sign);
            let length = turned.length();
            if length > 1e-12 {
                turned * (1.0 / length)
            } else {
                *normal
            }
        })
        .collect()
}

/// Keep interpolated vertex normals consistent with the winding of each
/// tessellated triangle.  ACIS loops can arrive with either orientation, while
/// the GPU's `front_facing` flag is derived from the emitted triangle winding.
/// Aligning the three normals as a group avoids abrupt lighting inversions at
/// loop seams and keeps Gooch shading stable for conceptual views.
fn align_normals_to_triangles(triangles: &[Vector3], mut normals: Vec<Vector3>) -> Vec<Vector3> {
    for (triangle, normal_triplet) in triangles.as_chunks::<3>().0.iter().zip(normals.as_chunks_mut::<3>().0.iter_mut()) {
        let geometric = (triangle[1] - triangle[0]).cross(&(triangle[2] - triangle[0]));
        if geometric.length_squared() <= 1e-24 {
            continue;
        }
        // The sum is proportional to the interpolated normal at the triangle's
        // center. A single corner can oppose the winding on a curved face.
        let average = normal_triplet[0] + normal_triplet[1] + normal_triplet[2];
        let reference = if average.length_squared() > 1e-24 {
            Some(average)
        } else {
            normal_triplet
                .iter()
                .copied()
                .find(|normal| normal.length_squared() > 1e-24)
        };
        if let Some(reference) = reference {
            if geometric.dot(&reference) < 0.0 {
                for normal in normal_triplet {
                    *normal = -*normal;
                }
            }
        }
    }
    normals
}

/// For a color that is changed to one without a number. 7 stays: it is drawn
/// in the contrast color whatever `rgb` says.
fn drop_color_number(style: &mut super::scene::Style) {
    style.aci = style.aci.filter(|_| style.aci7);
}

fn apply_face_color(style: &mut super::scene::Style, mode: visual_style::FaceColorMode) {
    use visual_style::FaceColorMode;

    if matches!(mode, FaceColorMode::Mono | FaceColorMode::Tint | FaceColorMode::Desaturate) {
        drop_color_number(style);
    }
    let rgb = &mut style.rgb;
    match mode {
        FaceColorMode::Object => {}
        FaceColorMode::Mono => {
            let gray = (0.299 * rgb[0] as f64 + 0.587 * rgb[1] as f64 + 0.114 * rgb[2] as f64)
                .round()
                .clamp(0.0, 255.0) as u8;
            *rgb = [gray, gray, gray];
        }
        FaceColorMode::Tint => {
            rgb[0] = ((rgb[0] as f64 * 0.7 + 255.0 * 0.3).round()).clamp(0.0, 255.0) as u8;
            rgb[1] = ((rgb[1] as f64 * 0.75 + 180.0 * 0.25).round()).clamp(0.0, 255.0) as u8;
        }
        FaceColorMode::Desaturate => {
            let gray = (rgb[0] as u16 + rgb[1] as u16 + rgb[2] as u16) / 3;
            for channel in rgb.iter_mut() {
                *channel = ((*channel as u16 + gray) / 2) as u8;
            }
        }
        // The actual background is supplied by the GPU at render time; keep
        // the object color here rather than baking an arbitrary background.
        FaceColorMode::Background => {}
        // Custom mono color is not exposed on the resolved style yet.
        FaceColorMode::Custom => {}
    }
}

pub(crate) struct ArcAnchor {
    pub position: Vector3,
    pub rotation: f64,
}

pub(crate) fn arc_anchors(
    center: Vector3,
    radius: f64,
    start: f64,
    widths: &[f64],
    reverse: bool,
) -> Vec<ArcAnchor> {
    let radius = if radius.abs() < 1e-9 { 1.0 } else { radius };
    let direction = if reverse { -1.0 } else { 1.0 };
    let mut angle = start;
    let mut anchors = Vec::with_capacity(widths.len());
    for width in widths {
        let step = width / radius;
        let middle = angle + direction * step * 0.5;
        anchors.push(ArcAnchor {
            position: center + Vector3::new(middle.cos(), middle.sin(), 0.0) * radius.abs(),
            rotation: middle + direction * std::f64::consts::FRAC_PI_2,
        });
        angle += direction * step;
    }
    anchors
}

fn ole_corners(upper_left: Vector3, lower_right: Vector3) -> [Vector3; 4] {
    [
        Vector3::new(upper_left.x, lower_right.y, upper_left.z),
        Vector3::new(lower_right.x, lower_right.y, lower_right.z),
        Vector3::new(lower_right.x, upper_left.y, lower_right.z),
        upper_left,
    ]
}

#[cfg(feature = "render")]
fn quad_triangles(
    corners: [Vector3; 4],
    _width: f32,
    _height: f32,
) -> (Vec<Vector3>, Vec<[f32; 2]>) {
    let uvs = [
        [0.0, 1.0],
        [1.0, 1.0],
        [1.0, 0.0],
        [0.0, 1.0],
        [1.0, 0.0],
        [0.0, 0.0],
    ];
    let triangles = vec![
        corners[0], corners[1], corners[2], corners[0], corners[2], corners[3],
    ];
    (triangles, uvs.to_vec())
}

#[cfg(feature = "render")]
fn bound_raster_triangles(image: &crate::entities::RasterImage, ring: &[Vector2]) -> (Vec<Vector3>, Vec<[f32; 2]>) {
    let sense = if image.clip_boundary.clip_mode == crate::entities::ClipMode::Inside {
        ClipSense::KeepOutside
    } else {
        ClipSense::KeepInside
    };
    let a = Vector3::ZERO;
    let b = Vector3::new(image.size.x, 0.0, 0.0);
    let c = Vector3::new(image.size.x, image.size.y, 0.0);
    let d = Vector3::new(0.0, image.size.y, 0.0);
    let pieces = convex_pieces(ring);
    let mut triangles = Vec::new();
    let mut uvs = Vec::new();
    for subject in [[a, b, c], [a, c, d]] {
        for_each_clipped_triangle(&subject, &pieces, sense, |triangle| {
            for point in triangle {
                triangles.push(image.insertion_point + image.u_vector * point.x + image.v_vector * point.y);
                uvs.push([(point.x / image.size.x) as f32, 1.0 - (point.y / image.size.y) as f32]);
            }
        });
    }
    (triangles, uvs)
}

#[cfg(feature = "render")]
fn clip_triangles(image: &crate::entities::RasterImage) -> (Vec<Vector3>, Vec<[f32; 2]>) {
    let boundary = &image.clip_boundary;
    let polygon = super::raster_placement::pixel_edges(image);
    let map = |point: Vector2| {
        (
            image.insertion_point + image.u_vector * point.x + image.v_vector * point.y,
            [
                (point.x / image.size.x.max(1.0)) as f32,
                1.0 - (point.y / image.size.y.max(1.0)) as f32,
            ],
        )
    };
    let inverted = boundary.clip_mode == crate::entities::ClipMode::Inside;
    let outer = if inverted {
        vec![
            Vector2::new(0.0, 0.0),
            Vector2::new(image.size.x, 0.0),
            Vector2::new(image.size.x, image.size.y),
            Vector2::new(0.0, image.size.y),
        ]
    } else {
        Vec::new()
    };
    let mut flat = Vec::new();
    let mut located = Vec::new();
    for point in outer.iter().chain(polygon.iter()) {
        let (world, uv) = map(*point);
        flat.push(point.x);
        flat.push(point.y);
        located.push((world, uv));
    }
    let holes = if inverted {
        vec![outer.len()]
    } else {
        Vec::new()
    };
    let indices = crate::render::earcut(&flat, &holes);
    let mut triangles = Vec::new();
    let mut uvs = Vec::new();
    for index in indices {
        if let Some((point, uv)) = located.get(index) {
            triangles.push(*point);
            uvs.push(*uv);
        }
    }
    if triangles.is_empty() {
        return quad_triangles(image.corners(), image.size.x as f32, image.size.y as f32);
    }
    (triangles, uvs)
}

fn meta_point(bounds: (f64, f64, f64, f64), corners: [Vector3; 4], point: (f64, f64)) -> Vector3 {
    let (left, top, right, bottom) = bounds;
    let width = (right - left).abs().max(1e-9);
    let height = (bottom - top).abs().max(1e-9);
    let u = ((point.0 - left) / width).clamp(0.0, 1.0);
    let v = ((point.1 - top) / height).clamp(0.0, 1.0);
    let bottom_left = corners[0];
    let across = corners[1] - corners[0];
    let up = corners[3] - corners[0];
    bottom_left + across * u + up * (1.0 - v)
}

fn underlay_page(
    doc: &CadDocument,
    underlay: &crate::entities::Underlay,
) -> usize {
    let name = doc
        .objects
        .get(&underlay.definition_handle)
        .and_then(|object| match object {
            crate::objects::ObjectType::UnderlayDefinition(definition) => {
                Some(definition.page_name.as_str())
            }
            _ => None,
        })
        .unwrap_or("");
    name.parse::<usize>()
        .ok()
        .filter(|page| *page > 0)
        .map(|page| page - 1)
        .unwrap_or(0)
}

fn place_underlay_local(underlay: &crate::entities::Underlay, x: f64, y: f64) -> Vector3 {
    underlay_point(underlay, (0.0, 0.0), (1.0, 1.0), (x, y))
}

fn apply_underlay_appearance(
    scene: &mut Scene,
    styles: &mut StyleCache,
    stroke_from: usize,
    fill_from: usize,
    underlay: &crate::entities::Underlay,
) {
    let opacity = (1.0 - underlay.fade as f32 / 100.0).clamp(0.0, 1.0);
    let monochrome = underlay
        .flags
        .contains(crate::entities::UnderlayDisplayFlags::MONOCHROME);
    // Each shared style is faded once, then shared again. The entry keeps the
    // original alive so its address cannot be reused while it keys the map.
    type Shared = std::sync::Arc<super::scene::Style>;
    let mut faded: HashMap<*const super::scene::Style, (Shared, Shared)> = HashMap::new();
    let mut fade = |style: &Shared| {
        std::sync::Arc::clone(
            &faded
                .entry(std::sync::Arc::as_ptr(style))
                .or_insert_with(|| {
                    let changed = styles.edit(style, |style| {
                        style.opacity *= opacity;
                        if monochrome {
                            let gray = (0.299 * style.rgb[0] as f64
                                + 0.587 * style.rgb[1] as f64
                                + 0.114 * style.rgb[2] as f64)
                                .round()
                                .clamp(0.0, 255.0) as u8;
                            style.rgb = [gray, gray, gray];
                            drop_color_number(style);
                        }
                    });
                    (std::sync::Arc::clone(style), changed)
                })
                .1,
        )
    };
    let stroke_start = stroke_from.min(scene.strokes.len());
    for stroke in &mut scene.strokes[stroke_start..] {
        stroke.style = fade(&stroke.style);
    }
    let fill_start = fill_from.min(scene.fills.len());
    for fill in &mut scene.fills[fill_start..] {
        fill.style = fade(&fill.style);
    }
}

#[cfg(feature = "arch")]
fn profile_bounds(profiles: &[Vec<Vector3>]) -> Option<(Vector3, Vector3)> {
    let mut min = Vector3::new(f64::INFINITY, f64::INFINITY, f64::INFINITY);
    let mut max = Vector3::new(f64::NEG_INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    let mut found = false;
    for point in profiles.iter().flatten().copied() {
        if !point_is_finite(point) {
            continue;
        }
        min = Vector3::new(min.x.min(point.x), min.y.min(point.y), min.z.min(point.z));
        max = Vector3::new(max.x.max(point.x), max.y.max(point.y), max.z.max(point.z));
        found = true;
    }
    found.then_some((min, max))
}

#[cfg(feature = "arch")]
fn transform_bounds(transform: &Transform, min: Vector3, max: Vector3) -> (Vector3, Vector3) {
    let mut out_min = Vector3::new(f64::INFINITY, f64::INFINITY, f64::INFINITY);
    let mut out_max = Vector3::new(f64::NEG_INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for x in [min.x, max.x] {
        for y in [min.y, max.y] {
            for z in [min.z, max.z] {
                let point = transform.apply(Vector3::new(x, y, z));
                out_min = Vector3::new(
                    out_min.x.min(point.x),
                    out_min.y.min(point.y),
                    out_min.z.min(point.z),
                );
                out_max = Vector3::new(
                    out_max.x.max(point.x),
                    out_max.y.max(point.y),
                    out_max.z.max(point.z),
                );
            }
        }
    }
    (out_min, out_max)
}

#[cfg(feature = "arch")]
fn project_extent(min: Vector3, max: Vector3, axis: Vector3) -> f64 {
    let a = min.dot(&axis);
    let b = max.dot(&axis);
    (a - b).abs()
}

/// The nested insert that owns each attribute handle in the block of `entity`,
/// a top-level insert. Attributes are drawn with their insert's parent path,
/// so their primitives name the attribute, not the insert. Nested inserts
/// whose attributes cannot be told apart (a null or shared handle) are
/// returned apart: they are never culled.
fn attribute_owners(
    doc: &CadDocument,
    record: &crate::tables::BlockRecord,
) -> (HashMap<Handle, Handle>, Vec<Handle>) {
    let mut owners = HashMap::new();
    let mut ambiguous = Vec::new();
    for child in &record.entity_handles {
        if let Some(EntityType::Insert(nested)) = doc.get_entity(*child) {
            for attribute in &nested.attributes {
                let handle = attribute.common.handle;
                if handle.is_null() {
                    ambiguous.push(*child);
                } else if let Some(other) = owners.insert(handle, *child) {
                    ambiguous.extend([other, *child]);
                }
            }
        }
    }
    (owners, ambiguous)
}

/// Key of the block entity of a top-level insert that drew `source`: the
/// nested insert that holds it, its own handle, or the insert that owns it
/// when it is an attribute.
fn child_of(source: &EntityRef, owners: &HashMap<Handle, Handle>) -> Handle {
    match source.insert_path.get(1) {
        Some(nested) => *nested,
        None => owners.get(&source.handle).copied().unwrap_or(source.handle),
    }
}

/// Add to `bounds` the extents of each entity of the block of `top`, a
/// top-level insert, from the primitives it left in `scene`: keyed
/// `(top, child)`, where `child` is given by [`child_of`].
fn child_extents(
    scene: &Scene,
    top: Handle,
    owners: &HashMap<Handle, Handle>,
    bounds: &mut ModelBounds,
) {
    each_extent_point(scene, |source, point| {
        if source.insert_path.first() != Some(&top) {
            return;
        }
        let entry = bounds
            .entry((top, child_of(source, owners)))
            .or_insert((point, point));
        entry.0 = Vector3::new(
            entry.0.x.min(point.x),
            entry.0.y.min(point.y),
            entry.0.z.min(point.z),
        );
        entry.1 = Vector3::new(
            entry.1.x.max(point.x),
            entry.1.y.max(point.y),
            entry.1.z.max(point.z),
        );
    });
}

/// Every point that bounds what `scene` draws, with its source: stroke
/// samples and the analytic bounds of their curves (a sample can miss an
/// arc's extremum), fill triangles and the bounds of analytic surfaces, and
/// glyph boxes.
fn each_extent_point(scene: &Scene, mut add: impl FnMut(&EntityRef, Vector3)) {
    for stroke in &scene.strokes {
        stroke.points.iter().for_each(|p| add(&stroke.source, *p));
        for curve in &stroke.curves {
            let (low, high) = curve_extent(curve);
            add(&stroke.source, low);
            add(&stroke.source, high);
        }
    }
    for fill in &scene.fills {
        fill.triangles.iter().for_each(|p| add(&fill.source, *p));
        if let Some(surface) = &fill.analytic {
            let (low, high) = surface_extent(surface);
            add(&fill.source, low);
            add(&fill.source, high);
        }
    }
    for picture in &scene.pictures {
        picture
            .triangles
            .iter()
            .for_each(|p| add(&picture.source, *p));
    }
    for glyph in &scene.glyphs {
        if let Some((min, max)) = glyph_extent(glyph) {
            add(&glyph.source, min);
            add(&glyph.source, max);
        }
    }
}

fn component_min(a: Vector3, b: Vector3) -> Vector3 {
    Vector3::new(a.x.min(b.x), a.y.min(b.y), a.z.min(b.z))
}

fn component_max(a: Vector3, b: Vector3) -> Vector3 {
    Vector3::new(a.x.max(b.x), a.y.max(b.y), a.z.max(b.z))
}

/// A box holding all of `curve`: the whole ellipse for an elliptic arc, the
/// control points for a cubic with positive weights (its convex hull), and
/// [`UNBOUNDED`] for a cubic whose weights give no such guarantee.
///
/// This box decides culling, so it stays conservative: unlike
/// [`curve_bounds`](super::curves::curve_bounds), which frames a scene and
/// is exact for arcs, it never trusts samples, since a culled curve that was
/// visible would be lost.
fn curve_extent(curve: &Curve) -> (Vector3, Vector3) {
    match curve {
        Curve::Line { start, end } => super::curves::line_box(*start, *end),
        Curve::Elliptic { center, u, v, .. } => {
            // Each coordinate is c + u cos t + v sin t: amplitude |(u, v)|.
            let reach = Vector3::new(u.x.hypot(v.x), u.y.hypot(v.y), u.z.hypot(v.z));
            (*center - reach, *center + reach)
        }
        Curve::Cubic {
            p0,
            p1,
            p2,
            p3,
            weights,
        } => {
            if !weights.iter().all(|w| *w > 0.0) {
                return UNBOUNDED;
            }
            super::curves::control_box(&[*p0, *p1, *p2, *p3])
        }
    }
}

/// A box holding all of an analytic surface.
fn surface_extent(surface: &super::scene::CurvedSurface) -> (Vector3, Vector3) {
    let (center, reach) = match surface {
        super::scene::CurvedSurface::Sphere { center, radius, .. } => (*center, radius.abs()),
        super::scene::CurvedSurface::Torus {
            center,
            major,
            minor,
            ..
        } => (*center, major.abs() + minor.abs()),
    };
    let reach = Vector3::new(reach, reach, reach);
    (center - reach, center + reach)
}

/// A box generously holding a run of text, on the side of its anchor that the
/// justification sends it. A little too long only costs a clip that cuts
/// nothing; too short loses text that shows.
fn glyph_box(glyph: &super::scene::GlyphRun) -> [Vector3; 4] {
    let width = glyph.height
        * glyph.width_factor.abs().max(0.1)
        * glyph.text.chars().count().max(1) as f64
        * 1.2;
    let (mut from, mut to) = match glyph.horizontal {
        // Centre and middle.
        1 | 4 => (-width / 2.0, width / 2.0),
        // Right.
        2 => (-width, 0.0),
        // Left, and aligned and fit, which start at their anchor.
        _ => (0.0, width),
    };
    if glyph.backward {
        (from, to) = (-to, -from);
    }
    // Room for overhanging and slanted letters.
    let spare = glyph.height * (0.2 + glyph.oblique.tan().abs().min(2.0));
    let (from, to) = (from - spare, to + spare);
    [(from, -1.5), (to, -1.5), (to, 1.5), (from, 1.5)]
        .map(|(x, y)| glyph.anchor + glyph.axis_x * x + glyph.axis_y * (y * glyph.height))
}

/// The extents of [`glyph_box`].
fn glyph_extent(glyph: &super::scene::GlyphRun) -> Option<(Vector3, Vector3)> {
    let corners = glyph_box(glyph);
    let mut min = corners[0];
    let mut max = corners[0];
    for c in corners {
        min = component_min(min, c);
        max = component_max(max, c);
    }
    Some((min, max))
}

/// Extents of everything `scene` holds, glyphs by their estimated box (see
/// [`each_extent_point`]).
fn scene_extent(scene: &Scene) -> Option<(Vector3, Vector3)> {
    let mut min = Vector3::new(f64::INFINITY, f64::INFINITY, f64::INFINITY);
    let mut max = Vector3::new(f64::NEG_INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    each_extent_point(scene, |_, point| {
        min = component_min(min, point);
        max = component_max(max, point);
    });
    (min.x <= max.x).then_some((min, max))
}

#[cfg(feature = "arch")]
fn point_is_finite(point: Vector3) -> bool {
    point.x.is_finite() && point.y.is_finite() && point.z.is_finite()
}

#[cfg(feature = "aec")]
fn aec_block_rank(name: &str) -> u8 {
    let name = name.trim().to_ascii_uppercase();
    for (suffix, rank) in [
        ("_P", 0),
        ("-P", 0),
        (" _P", 0),
        ("_M", 1),
        ("-M", 1),
        (" _M", 1),
        ("_PLAN", 0),
        ("_MODEL", 1),
    ] {
        if name.ends_with(suffix) {
            return rank;
        }
    }
    2
}

#[cfg(feature = "arch")]
fn opening_symbol(
    opening: &crate::classes::aec::arch::OpeningGeometry,
    kind: crate::classes::aec::arch::ArchKind,
) -> Vec<Vec<Vector3>> {
    use crate::classes::aec::arch::ArchKind;

    let up = Vector3::UNIT_Z;
    let half = opening.across * (opening.depth * 0.5);
    let start_low = opening.origin - half;
    let start_high = opening.origin + half;
    let end = opening.origin + opening.along * opening.width;
    let end_low = end - half;
    let end_high = end + half;
    let top = up * opening.height;

    let mut out = vec![
        vec![start_low, start_high],
        vec![end_low, end_high],
        vec![start_low + top, start_high + top],
        vec![end_low + top, end_high + top],
        vec![start_low, start_low + top],
        vec![start_high, start_high + top],
        vec![end_low, end_low + top],
        vec![end_high, end_high + top],
    ];
    match kind {
        ArchKind::Door => {
            let leaf = opening.origin + opening.across * opening.width;
            out.push(vec![opening.origin, leaf]);
            out.push(quarter_arc(
                opening.origin,
                opening.along,
                opening.across,
                opening.width,
                16,
            ));
        }
        ArchKind::Window => {
            for fraction in [0.25, 0.5, 0.75] {
                let offset = opening.across * (opening.depth * (fraction - 0.5));
                out.push(vec![opening.origin + offset, end + offset]);
            }
            let middle = up * (opening.height * 0.5);
            out.push(vec![opening.origin + middle, end + middle]);
        }
        _ => {}
    }
    out
}

#[cfg(feature = "arch")]
fn quarter_arc(
    center: Vector3,
    along: Vector3,
    across: Vector3,
    radius: f64,
    segments: usize,
) -> Vec<Vector3> {
    (0..=segments)
        .map(|index| {
            let angle = std::f64::consts::FRAC_PI_2 * index as f64 / segments as f64;
            center + along * (radius * angle.cos()) + across * (radius * angle.sin())
        })
        .collect()
}

#[cfg(feature = "arch")]
fn stair_symbol(stair: &crate::classes::aec::arch::StairGeometry) -> Vec<Vec<Vector3>> {
    let half = stair.across * (stair.width * 0.5);
    let start_low = stair.origin - half;
    let start_high = stair.origin + half;
    let end = stair.origin + stair.along * stair.run;
    let end_low = end - half;
    let end_high = end + half;
    let mut out = vec![vec![start_low, end_low, end_high, start_high, start_low]];
    let steps = ((stair.height / 175.0).round() as usize).clamp(2, 64);
    for index in 0..=steps {
        let distance = stair.run * index as f64 / steps as f64;
        let point = stair.origin + stair.along * distance;
        out.push(vec![point - half, point + half]);
    }
    for side in [-1.0, 1.0] {
        let offset = stair.across * (stair.width * 0.5 * side);
        out.push(vec![
            stair.origin + offset,
            end + offset + Vector3::UNIT_Z * stair.height,
        ]);
    }
    out
}

#[cfg(feature = "arch")]
fn railing_symbol(railing: &crate::classes::aec::arch::RailingGeometry) -> Vec<Vec<Vector3>> {
    let end = railing.origin + railing.along * railing.run;
    let mut out = vec![
        vec![railing.origin, end],
        vec![
            railing.origin + Vector3::UNIT_Z * railing.height,
            end + Vector3::UNIT_Z * railing.height,
        ],
    ];
    for fraction in [1.0 / 3.0, 2.0 / 3.0] {
        let height = Vector3::UNIT_Z * (railing.height * fraction);
        out.push(vec![railing.origin + height, end + height]);
    }
    let mut distance = 0.0;
    while distance <= railing.run + 1e-6 && out.len() < 512 {
        let point = railing.origin + railing.along * distance;
        out.push(vec![point, point + Vector3::UNIT_Z * railing.height]);
        distance += railing.post_spacing.max(1e-6);
    }
    out
}

#[cfg(feature = "arch")]
fn curtain_wall_symbol(wall: &crate::classes::aec::arch::CurtainWallGeometry) -> Vec<Vec<Vector3>> {
    let half = wall.across * (wall.depth * 0.5);
    let base_low = wall.origin - half;
    let base_high = wall.origin + half;
    let end_low = base_low + wall.along * wall.length;
    let end_high = base_high + wall.along * wall.length;
    let up = Vector3::UNIT_Z * wall.height;
    let mut out = vec![
        vec![base_low, end_low],
        vec![base_high, end_high],
        vec![base_low + up, end_low + up],
        vec![base_high + up, end_high + up],
        vec![base_low, base_low + up],
        vec![base_high, base_high + up],
        vec![end_low, end_low + up],
        vec![end_high, end_high + up],
    ];
    let panels = ((wall.length / 1200.0).round() as usize).clamp(1, 512);
    for index in 1..panels {
        let distance = wall.length * index as f64 / panels as f64;
        let low = base_low + wall.along * distance;
        let high = base_high + wall.along * distance;
        out.push(vec![low, low + up]);
        out.push(vec![high, high + up]);
    }
    out
}

#[cfg(feature = "arch")]
fn grid_symbol(grid: &crate::classes::aec::arch::GridGeometry) -> Vec<Vec<Vector3>> {
    let mut out = Vec::new();
    let along_positions = grid_axis_positions(grid.length, grid.spacing);
    let across_positions = grid_axis_positions(grid.width, grid.spacing);
    for distance in &along_positions {
        let start = grid.origin + grid.along * *distance;
        out.push(vec![start, start + grid.across * grid.width]);
    }
    for distance in &across_positions {
        let start = grid.origin + grid.across * *distance;
        out.push(vec![start, start + grid.along * grid.length]);
    }
    let corner = grid.origin;
    out.push(vec![
        corner,
        corner + grid.along * grid.length,
        corner + grid.along * grid.length + grid.across * grid.width,
        corner + grid.across * grid.width,
        corner,
    ]);
    out
}

#[cfg(feature = "arch")]
fn grid_axis_positions(extent: f64, spacing: f64) -> Vec<f64> {
    let spacing = spacing.max(1e-6);
    let mut positions = vec![0.0];
    let mut distance = spacing;
    while distance < extent - 1e-6 && positions.len() < 512 {
        positions.push(distance);
        distance += spacing;
    }
    positions.push(extent);
    positions
}

fn infinite_reach(doc: &CadDocument) -> f64 {
    let min = doc.header.model_space_extents_min;
    let max = doc.header.model_space_extents_max;
    if min.x < max.x && min.y < max.y {
        (max - min).length().max(1.0) * 1_000_000.0
    } else {
        1.0e9
    }
}

fn frame_shows(mode: i16, plot: bool) -> bool {
    matches!(mode, 1) || (!plot && matches!(mode, 2))
}

fn wipeout_boundary(wipeout: &crate::entities::Wipeout) -> Option<Vec<Vector3>> {
    if !wipeout.clipping_enabled
        || !wipeout
            .flags
            .contains(crate::entities::WipeoutDisplayFlags::USE_CLIPPING_BOUNDARY)
        || wipeout.clip_boundary_vertices.len() < 2
    {
        return None;
    }
    let boundary = if wipeout.clip_type == crate::entities::WipeoutClipType::Rectangular
        && wipeout.clip_boundary_vertices.len() >= 2
    {
        let min = wipeout.clip_boundary_vertices[0];
        let max = wipeout.clip_boundary_vertices[1];
        [
            Vector2::new(min.x.min(max.x), min.y.min(max.y)),
            Vector2::new(max.x.max(min.x), min.y.min(max.y)),
            Vector2::new(max.x.max(min.x), max.y.max(min.y)),
            Vector2::new(min.x.min(max.x), max.y.max(min.y)),
        ]
        .to_vec()
    } else {
        wipeout.clip_boundary_vertices.clone()
    };
    let to_world = |point: Vector2| {
        wipeout.insertion_point
            + wipeout.u_vector * (point.x + wipeout.size.x * 0.5)
            + wipeout.v_vector * (wipeout.size.y * 0.5 - point.y)
    };
    (boundary.len() >= 3).then(|| boundary.into_iter().map(to_world).collect())
}

fn wipeout_triangles(outer: &[Vector3; 4], clip: Option<&[Vector3]>, inverted: bool) -> Vec<Vector3> {
    let Some(clip) = clip else {
        return fan_triangles(outer);
    };
    if !inverted {
        let flat: Vec<f64> = clip.iter().flat_map(|point| [point.x, point.y]).collect();
        let indices = crate::render::earcut(&flat, &[]);
        return if indices.is_empty() {
            fan_triangles(outer)
        } else {
            indices.into_iter().map(|i| clip[i]).collect()
        };
    }
    let flat: Vec<f64> = outer.iter().chain(clip).flat_map(|point| [point.x, point.y]).collect();
    crate::render::earcut(&flat, &[outer.len()])
        .into_iter()
        .map(|i| if i < outer.len() { outer[i] } else { clip[i - outer.len()] })
        .collect()
}

fn extent_is_real(min: Vector3, max: Vector3) -> bool {
    min.x <= max.x
        && min.y <= max.y
        && min.z <= max.z
        && (min.x < max.x || min.y < max.y || min.z < max.z)
        && min.x.is_finite()
        && max.x.is_finite()
        && min.y.is_finite()
        && max.y.is_finite()
}

fn matrix_from_rows(values: &[f64; 16]) -> Matrix4 {
    let mut matrix = Matrix4::zero();
    for row in 0..4 {
        matrix.m[row].copy_from_slice(&values[row * 4..row * 4 + 4]);
    }
    matrix
}

fn underlay_point(
    underlay: &crate::entities::Underlay,
    media_min: (f64, f64),
    _media_max: (f64, f64),
    point: (f64, f64),
) -> Vector3 {
    let local_x = (point.0 - media_min.0) * underlay.x_scale;
    let local_y = (point.1 - media_min.1) * underlay.y_scale;
    let (sin, cos) = underlay.rotation.sin_cos();
    underlay.insertion_point
        + Matrix3::arbitrary_axis(underlay.normal)
            * Vector3::new(
                cos * local_x - sin * local_y,
                sin * local_x + cos * local_y,
                0.0,
            )
}

fn world(transform: &Transform, points: Vec<Vector3>) -> Vec<Vector3> {
    points
        .into_iter()
        .map(|point| transform.apply(point))
        .collect()
}

fn find_font_file(
    dirs: &[std::path::PathBuf],
    name: &str,
    extensions: &[&str],
) -> Option<std::path::PathBuf> {
    // Drawings often preserve the absolute path from the machine that wrote
    // them. When that machine's path is unavailable, the configured font
    // directories should still be able to resolve the same file by basename.
    let basename = std::path::Path::new(name)
        .file_name()
        .and_then(|file| file.to_str())
        .filter(|file| *file != name);
    for dir in dirs {
        for candidate in [Some(name), basename].into_iter().flatten() {
            for extension in extensions {
                let path = if extension.is_empty() {
                    dir.join(candidate)
                } else {
                    dir.join(format!("{candidate}.{extension}"))
                };
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }
    None
}

/// A linetype mark that draws text or a shape.
fn is_complex_mark(mark: &super::style::PatternMark) -> bool {
    mark.text.is_some() || mark.shape_number.is_some()
}

/// The polyline complex linetype marks are placed along: the chord samples,
/// or a coarse sampling of the curves when there are none.
fn curve_polyline(curves: &[Curve], samples: &[Vector3]) -> Vec<Vector3> {
    if samples.len() >= 2 {
        samples.to_vec()
    } else {
        curves
            .iter()
            .flat_map(|curve| sample_curve(curve, 8))
            .collect()
    }
}

fn point_along(points: &[Vector3], distance: f64) -> Option<(Vector3, Vector3)> {
    let mut remaining = distance.max(0.0);
    for pair in points.windows(2) {
        let delta = pair[1] - pair[0];
        let length = delta.length();
        if length <= 1e-12 {
            continue;
        }
        if remaining <= length {
            let t = remaining / length;
            let tangent = delta * (1.0 / length);
            return Some((pair[0] + delta * t, tangent));
        }
        remaining -= length;
    }
    let last = points.last()?;
    let prev = points.get(points.len().saturating_sub(2))?;
    let delta = *last - *prev;
    let length = delta.length();
    if length <= 1e-12 {
        return None;
    }
    Some((*last, delta * (1.0 / length)))
}

/// The most a transform stretches, and how far it moves, in the plane.
fn transform_size(transform: &Transform) -> (f64, f64) {
    let [x, y] = [transform.matrix.m[0], transform.matrix.m[1]];
    let length = |row: [f64; 4]| row[0].hypot(row[1]).hypot(row[2]);
    (length(x).max(length(y)), x[3].abs().max(y[3].abs()))
}

/// From the plane of the clip to the scene, and the size there of the largest
/// number on the way.
fn clip_to_world(filter: &crate::objects::SpatialFilter, block_to_world: &Transform) -> Option<(Transform, f64)> {
    // The stored matrices both start in the parent space at clip creation.
    // Undo the world-to-clip map, then apply the original inverse INSERT
    // before placing the boundary in the current block instance.
    let m = &filter.clip_bound_transform.m;
    let linear = Matrix3::from_rows(
        [m[0][0], m[0][1], m[0][2]],
        [m[1][0], m[1][1], m[1][2]],
        [m[2][0], m[2][1], m[2][2]],
    ).inverse()?;
    let translation = linear * -Vector3::new(m[0][3], m[1][3], m[2][3]);
    let clip_to_original = Matrix4::translation(translation.x, translation.y, translation.z)
        * Matrix4::from_matrix3(linear);
    let to_block = Transform::from_matrix(filter.inverse_block_transform);
    let (shrink, offset) = transform_size(&to_block);
    let size = transform_size(block_to_world).0 * offset.max(shrink * translation.x.abs().max(translation.y.abs()));
    Some((Transform::from_matrix(to_block.matrix * clip_to_original).then(block_to_world), size))
}

fn clip_polygon_world(points: &[Vector2], clip_to_world: &Transform) -> Option<Vec<Vector2>> {
    let local = match points {
        [] | [_] => return None,
        [low, high] => super::clip::rectangle(*low, *high),
        polygon => polygon.to_vec(),
    };
    let mut polygon: Vec<Vector2> = local
        .into_iter()
        .map(|point| {
            let world = clip_to_world.apply(Vector3::new(point.x, point.y, 0.0));
            Vector2::new(world.x, world.y)
        })
        .collect();
    polygon.dedup();
    if polygon.last() == polygon.first() {
        polygon.pop();
    }
    if polygon.len() >= 3 && polygon.iter().all(|p| p.x.is_finite() && p.y.is_finite()) {
        let area: f64 = polygon
            .iter()
            .enumerate()
            .map(|(index, point)| {
                let next = polygon[(index + 1) % polygon.len()];
                point.x * next.y - next.x * point.y
            })
            .sum();
        if area < 0.0 {
            polygon.reverse();
        }
        if area != 0.0 {
            return Some(polygon);
        }
    }
    None
}

fn spatial_filter<'a>(
    doc: &'a CadDocument,
    insert: &Insert,
) -> Option<&'a crate::objects::SpatialFilter> {
    let dictionary = insert.common.xdictionary_handle?;
    let crate::objects::ObjectType::Dictionary(dictionary) = doc.objects.get(&dictionary)? else {
        return None;
    };
    let filter_dictionary = dictionary
        .entries
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("ACAD_FILTER"))
        .map(|(_, handle)| *handle)?;
    let crate::objects::ObjectType::Dictionary(filter_dictionary) =
        doc.objects.get(&filter_dictionary)?
    else {
        return None;
    };
    let spatial = filter_dictionary
        .entries
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("SPATIAL"))
        .map(|(_, handle)| *handle)?;
    match doc.objects.get(&spatial)? {
        crate::objects::ObjectType::SpatialFilter(filter) => Some(filter),
        _ => None,
    }
}

/// Clips what was drawn since the given marks to `polygon`. A concave boundary
/// (an L shaped viewport) is cut into convex pieces and the geometry clipped to
/// each.
#[expect(clippy::too_many_arguments, reason = "the scene and the marks where the clipped geometry starts in each of its lists, the polygon and the sampling setting")]
fn clip_recent_geometry(
    scene: &mut Scene,
    patterns: &[Vec<f64>],
    stroke_from: usize,
    fill_from: usize,
    glyph_from: usize,
    picture_from: usize,
    (sense, polygon, edge_lines): (ClipSense, &[Vector2], Option<EdgeLines>),
    curve_samples: bool,
) {
    if polygon.len() < 3 {
        return;
    }
    let cut = StrokeCut::new(polygon, sense, edge_lines, sense == ClipSense::KeepOutside);
    let clip = &cut.polygon;
    let convex = || cut.convex();
    let mut stops = Vec::new();
    for stroke in scene.strokes.split_off(stroke_from) {
        cut.emit(&mut scene.strokes, stroke, patterns, curve_samples, &mut stops);
    }
    for fill in scene.fills.split_off(fill_from) {
        match clip.classify(Bounds::from_points(fill.triangles.iter().copied().map(xy))) {
            Cut::Keep => scene.fills.push(fill),
            Cut::Drop => {}
            Cut::Crosses => {
                if let Some(fill) = clip_fill(fill, convex(), sense) {
                    scene.fills.push(fill);
                }
            }
        }
    }
    for picture in scene.pictures.split_off(picture_from) {
        match clip.classify(Bounds::from_points(picture.triangles.iter().copied().map(xy))) {
            Cut::Keep => scene.pictures.push(picture),
            Cut::Drop => {}
            Cut::Crosses => {
                if let Some(picture) = clip_picture(picture, convex(), sense) {
                    scene.pictures.push(picture);
                }
            }
        }
    }
    let mut index = 0;
    scene.glyphs.retain(|glyph| {
        index += 1;
        if index <= glyph_from {
            return true;
        }
        let ink = glyph_box(glyph);
        match clip.classify(Bounds::from_points(ink.iter().copied().map(xy))) {
            Cut::Keep => true,
            Cut::Drop => false,
            Cut::Crosses => sense == ClipSense::KeepOutside
                || convex().iter().any(|piece| !super::clip::clip_polygon(&ink, piece).is_empty()),
        }
    });
}

/// The widest lineweight AutoCAD has.
const MAX_LINEWEIGHT_MM: f64 = 2.11;

struct StrokeCut {
    polygon: PolygonCut,
    logical: bool,
    /// Sheet units to the millimetre where strokes whose width reaches the
    /// boundary are left to the caller.
    overhang: Option<f64>,
    pieces: std::cell::OnceCell<Vec<Vec<Vector2>>>,
}

impl StrokeCut {
    fn new(ring: &[Vector2], sense: ClipSense, edge_lines: Option<EdgeLines>, logical: bool) -> Self {
        Self {
            polygon: PolygonCut::new(ring, sense).with_edge_lines(edge_lines),
            logical,
            overhang: None,
            pieces: std::cell::OnceCell::new(),
        }
    }

    fn convex(&self) -> &[Vec<Vector2>] {
        self.pieces.get_or_init(|| convex_pieces(&self.polygon.ring))
    }

    fn emit(
        &self,
        strokes: &mut Vec<Stroke>,
        stroke: Stroke,
        patterns: &[Vec<f64>],
        curve_samples: bool,
        stops: &mut Vec<f64>,
    ) {
        if let Some(half) = self.overhang.map(|unit| stroke.style.lineweight_mm * 0.5 * unit).filter(|half| *half > 0.0) {
            let Bounds { low, high } = stroke_bounds(&stroke);
            let reach = Vector2::new(half, half);
            if self.polygon.classify(Bounds { low: low - reach, high: high + reach }) != Cut::Drop {
                strokes.push(stroke);
            }
            return;
        }
        match self.polygon.classify(stroke_bounds(&stroke)) {
            Cut::Keep => strokes.push(stroke),
            Cut::Drop => {}
            Cut::Crosses if stroke.dot => {
                if stroke.points.first().is_some_and(|p| self.polygon.keeps_dot(xy(*p))) {
                    strokes.push(stroke);
                }
            }
            Cut::Crosses if stroke.curves.iter().all(|curve| matches!(curve, Curve::Line { .. })) => {
                clip_linear_stroke(strokes, &stroke, patterns, |a, b, keep| {
                    self.polygon.segments(a, b, stops, keep);
                });
            }
            Cut::Crosses if self.logical => {
                let pieces = super::curves::clip_curves_to_boundary(&stroke.curves, &self.polygon, stroke.pattern.is_some(), stops);
                emit_clipped_curves(strokes, &stroke, patterns, pieces, curve_samples);
            }
            Cut::Crosses => {
                for piece in self.convex() {
                    if let Some(pattern) = stroke.pattern.as_deref().copied() {
                        clip_patterned_stroke(strokes, &stroke, pattern, patterns, piece);
                    } else {
                        for curve in super::curves::clip_curves(&stroke.curves, piece) {
                            strokes.push(clipped_curve(&stroke, curve, curve_samples));
                        }
                    }
                }
            }
        }
    }
}

fn emit_clipped_curves(
    strokes: &mut Vec<Stroke>,
    stroke: &Stroke,
    patterns: &[Vec<f64>],
    pieces: Vec<(Curve, f64)>,
    curve_samples: bool,
) {
    let period = stroke.pattern.as_ref().map_or(0.0, |pattern| {
        pattern.stretch * patterns[pattern.pattern as usize].iter().map(|element| element.abs()).sum::<f64>()
    });
    let mut current: Option<Stroke> = None;
    let mut expected = 0.0;
    for (curve, offset) in pieces {
        let points = if curve_samples || stroke.pattern.is_some() {
            sample_curve(&curve, 12)
        } else {
            curve_ends(std::slice::from_ref(&curve))
        };
        let joins = current.as_ref().is_some_and(|piece| {
            (stroke.pattern.is_none() || (offset - expected).abs() < 1e-7)
                && piece.points.last().zip(points.first()).is_some_and(|(a, b)| (*a - *b).length_squared() < 1e-14)
        });
        expected = offset + if stroke.pattern.is_some() { super::curves::curve_length(&curve) } else { 0.0 };
        if joins {
            let piece = current.as_mut().unwrap();
            piece.points.extend(points.into_iter().skip(1));
            piece.curves.push(curve);
        } else {
            if let Some(piece) = current.take() {
                strokes.push(piece);
            }
            let pattern = stroke.pattern.as_ref().map(|pattern| {
                let phase = pattern.phase + offset;
                let phase = if period > 0.0 && period.is_finite() { phase.rem_euclid(period) } else { phase };
                Box::new(StrokePattern { phase, ..**pattern })
            });
            current = Some(Stroke {
                points, closed: false, dot: false, style: std::sync::Arc::clone(&stroke.style),
                source: stroke.source.clone(), path: stroke.path, curves: vec![curve], pattern, order: stroke.order,
            });
        }
    }
    if let Some(piece) = current {
        strokes.push(piece);
    }
}

fn clipped_curve(stroke: &Stroke, curve: Curve, curve_samples: bool) -> Stroke {
    let points = if curve_samples {
        sample_curve(&curve, 12)
    } else {
        curve_ends(std::slice::from_ref(&curve))
    };
    Stroke {
        points,
        closed: false,
        dot: false,
        style: std::sync::Arc::clone(&stroke.style),
        source: stroke.source.clone(),
        path: stroke.path,
        curves: vec![curve],
        pattern: None,
        order: stroke.order,
    }
}

fn stroke_bounds(stroke: &Stroke) -> Bounds {
    let curves = stroke.curves.iter().filter(|curve| !matches!(curve, Curve::Line { .. })).flat_map(|curve| {
        let (low, high) = curve_extent(curve);
        [xy(low), xy(high)]
    });
    Bounds::from_points(stroke.points.iter().copied().map(xy).chain(curves))
}

fn clip_linear_stroke(
    strokes: &mut Vec<Stroke>,
    stroke: &Stroke,
    patterns: &[Vec<f64>],
    mut cut: impl FnMut(Vector3, Vector3, &mut dyn FnMut(Vector3, Vector3)),
) {
    let mut points = Vec::new();
    let mut along = 0.0;
    let mut run_start = 0.0;
    let mut emit = |points: Vec<_>, offset: f64| {
        if points.len() < 2 {
            return;
        }
        let pattern = stroke.pattern.as_ref().map(|pattern| {
            let period: f64 = patterns[pattern.pattern as usize].iter().map(|len| len.abs()).sum();
            let length = period * pattern.stretch;
            let phase = pattern.phase + offset;
            let phase = if length > 0.0 && length.is_finite() { phase.rem_euclid(length) } else { phase };
            Box::new(StrokePattern { phase, ..**pattern })
        });
        strokes.push(Stroke {
            points,
            closed: false,
            dot: false,
            style: std::sync::Arc::clone(&stroke.style),
            source: stroke.source.clone(),
            path: stroke.path,
            curves: Vec::new(),
            pattern,
            order: stroke.order,
        });
    };
    for pair in stroke.points.windows(2).filter(|pair| pair[0] != pair[1]) {
        cut(pair[0], pair[1], &mut |start, end| {
            if points.last() != Some(&start) {
                emit(std::mem::take(&mut points), run_start);
                run_start = along + (start - pair[0]).length();
                points.push(start);
            }
            points.push(end);
        });
        along += (pair[1] - pair[0]).length();
    }
    emit(points, run_start);
}

/// Counter-clockwise convex pieces covering a simple polygon (ear clipping).
/// A convex polygon comes back as it is.
fn convex_pieces(polygon: &[Vector2]) -> Vec<Vec<Vector2>> {
    let cross = |a: Vector2, b: Vector2, c: Vector2| {
        (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
    };
    let mut ring: Vec<_> = polygon.to_vec();
    ring.dedup_by(|a, b| (a.x - b.x).abs() < 1e-9 && (a.y - b.y).abs() < 1e-9);
    if ring.len() > 1 && (ring[0].x - ring[ring.len() - 1].x).abs() < 1e-9 && (ring[0].y - ring[ring.len() - 1].y).abs() < 1e-9 {
        ring.pop();
    }
    if ring.len() < 4 {
        return vec![polygon.to_vec()];
    }
    let area: f64 = (0..ring.len())
        .map(|i| {
            let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
            a.x * b.y - b.x * a.y
        })
        .sum();
    if area < 0.0 {
        ring.reverse();
    }
    let n = ring.len();
    if (0..n).all(|i| cross(ring[i], ring[(i + 1) % n], ring[(i + 2) % n]) >= -1e-9) {
        return vec![polygon.to_vec()];
    }
    let mut pieces = Vec::new();
    while ring.len() > 3 {
        let n = ring.len();
        let ear = (0..n).find(|&i| {
            let (a, b, c) = (ring[(i + n - 1) % n], ring[i], ring[(i + 1) % n]);
            cross(a, b, c) > 1e-9
                && !(0..n).any(|j| {
                    let p = ring[j];
                    j != (i + n - 1) % n
                        && j != i
                        && j != (i + 1) % n
                        && cross(a, b, p) >= 0.0
                        && cross(b, c, p) >= 0.0
                        && cross(c, a, p) >= 0.0
                })
        });
        // Collinear runs leave no ear: drop a flat vertex and carry on.
        let i = ear.unwrap_or_else(|| {
            (0..n)
                .find(|&i| cross(ring[(i + n - 1) % n], ring[i], ring[(i + 1) % n]).abs() <= 1e-9)
                .unwrap_or(0)
        });
        if ear.is_some() {
            pieces.push(vec![ring[(i + n - 1) % n], ring[i], ring[(i + 1) % n]]);
        }
        ring.remove(i);
    }
    pieces.push(ring);
    pieces
}

fn for_each_clipped_triangle(
    triangle: &[Vector3; 3], pieces: &[Vec<Vector2>], sense: ClipSense, mut visit: impl FnMut([Vector3; 3]),
) {
    let mut fan = |polygon: &[Vector3]| {
        for index in 1..polygon.len().saturating_sub(1) {
            visit([polygon[0], polygon[index], polygon[index + 1]]);
        }
    };
    if sense == ClipSense::KeepOutside {
        for polygon in super::polygon_cut::subtract_convex(triangle, pieces) {
            fan(&polygon);
        }
    } else {
        for polygon in pieces {
            fan(&super::clip::clip_polygon(triangle, polygon));
        }
    }
}

fn clip_fill(mut fill: super::Fill, pieces: &[Vec<Vector2>], sense: ClipSense) -> Option<super::Fill> {
        let mut triangles = Vec::new();
        let mut colours = Vec::new();
        let shaded = fill.vertex_rgb.len() == fill.triangles.len();
        for (number, corner) in fill.triangles.as_chunks::<3>().0.iter().enumerate() {
            for_each_clipped_triangle(corner, pieces, sense, |part| {
                triangles.extend(part);
                if shaded {
                    let rgb = &fill.vertex_rgb[number * 3..number * 3 + 3];
                    colours.extend(part.map(|point| colour_at(point, corner, rgb)));
                }
            });
        }
        fill.triangles = triangles;
        // A clipped face is no longer the whole analytic surface descriptor.
        fill.analytic = None;
        fill.vertex_rgb = colours;
        let mut normals = Vec::with_capacity(fill.triangles.len());
        for triangle in fill.triangles.as_chunks::<3>().0 {
            let normal = (triangle[1] - triangle[0]).cross(&(triangle[2] - triangle[0]));
            let normal = if normal.length_squared() > 1e-18 {
                normal * (1.0 / normal.length())
            } else {
                Vector3::ZERO
            };
            normals.extend([normal; 3]);
        }
        fill.normals = normals;
        (!fill.triangles.is_empty()).then_some(fill)
}

fn clip_picture(mut picture: super::Picture, pieces: &[Vec<Vector2>], sense: ClipSense) -> Option<super::Picture> {
        let mut triangles = Vec::new();
        let mut uvs = Vec::new();
        for (triangle, uv) in picture
            .triangles
            .as_chunks::<3>().0.iter()
            .zip(picture.uvs.as_chunks::<3>().0.iter())
        {
            if sense == ClipSense::KeepInside {
                for polygon in pieces {
                    for (points, coords) in clip_picture_triangle(triangle, uv, polygon) {
                        triangles.extend(points);
                        uvs.extend(coords);
                    }
                }
            } else {
                for_each_clipped_triangle(triangle, pieces, sense, |part| {
                    triangles.extend(part);
                    uvs.extend(part.map(|point| {
                        let weights = triangle_weights(point, triangle);
                        std::array::from_fn(|axis| (0..3).map(|i| weights[i] * f64::from(uv[i][axis])).sum::<f64>() as f32)
                    }));
                });
            }
        }
        picture.triangles = triangles;
        picture.uvs = uvs;
        (!picture.triangles.is_empty()).then_some(picture)
}

/// Pieces of a stroke kept whole with its pattern that lie inside `polygon`.
/// Each piece runs the way the stroke does and adds the arc length of its
/// start to the phase, so the pattern stays where it was along the stroke.
/// The phase is reduced to one period, which keeps it small for consumers
/// that work in `f32`.
fn clip_patterned_stroke(
    strokes: &mut Vec<Stroke>,
    stroke: &Stroke,
    pattern: StrokePattern,
    patterns: &[Vec<f64>],
    polygon: &[Vector2],
) {
    let pieces = super::curves::clip_curves_along(&stroke.curves, polygon);
    clip_patterned_pieces(strokes, stroke, pattern, patterns, pieces);
}

fn clip_patterned_pieces(
    strokes: &mut Vec<Stroke>,
    stroke: &Stroke,
    pattern: StrokePattern,
    patterns: &[Vec<f64>],
    pieces: Vec<(Curve, f64)>,
) {
    let period: f64 = patterns
        .get(pattern.pattern as usize)
        .map_or(0.0, |elements| {
            elements.iter().map(|element| element.abs()).sum()
        });
    let scaled = period * pattern.stretch;
    let phase_at = |offset: f64| {
        let phase = pattern.phase + offset;
        if scaled > 0.0 && scaled.is_finite() {
            phase.rem_euclid(scaled)
        } else {
            phase
        }
    };
    let piece = |points: Vec<Vector3>, curves: Vec<Curve>, offset: f64| Stroke {
        points,
        closed: false,
        dot: false,
        style: std::sync::Arc::clone(&stroke.style),
        source: stroke.source.clone(),
        path: stroke.path,
        curves,
        pattern: Some(Box::new(StrokePattern {
            phase: phase_at(offset),
            ..pattern
        })),
        order: stroke.order,
    };
    for (curve, offset) in pieces {
        strokes.push(piece(sample_curve(&curve, 12), vec![curve], offset));
    }
}

fn clip_picture_triangle(
    triangle: &[Vector3],
    uv: &[[f32; 2]],
    polygon: &[Vector2],
) -> Vec<(Vec<Vector3>, Vec<[f32; 2]>)> {
    if triangle.len() != 3 || uv.len() != 3 || polygon.len() < 3 {
        return Vec::new();
    }
    let mut output: Vec<(Vector3, [f32; 2])> =
        triangle.iter().copied().zip(uv.iter().copied()).collect();
    for index in 0..polygon.len() {
        if output.is_empty() {
            break;
        }
        let start = polygon[index];
        let end = polygon[(index + 1) % polygon.len()];
        let input = output;
        output = Vec::new();
        let mut previous = *input.last().unwrap();
        for current in input {
            let previous_inside = clip_inside(previous.0, start, end);
            let current_inside = clip_inside(current.0, start, end);
            if current_inside != previous_inside {
                output.push(clip_picture_intersection(previous, current, start, end));
            }
            if current_inside {
                output.push(current);
            }
            previous = current;
        }
    }
    let mut result = Vec::new();
    for index in 1..output.len().saturating_sub(1) {
        result.push((
            vec![output[0].0, output[index].0, output[index + 1].0],
            vec![output[0].1, output[index].1, output[index + 1].1],
        ));
    }
    result
}

fn clip_inside(point: Vector3, start: Vector2, end: Vector2) -> bool {
    (end.x - start.x) * (point.y - start.y) - (end.y - start.y) * (point.x - start.x) >= -1e-8
}

fn clip_picture_intersection(
    start: (Vector3, [f32; 2]),
    end: (Vector3, [f32; 2]),
    edge_start: Vector2,
    edge_end: Vector2,
) -> (Vector3, [f32; 2]) {
    let segment = end.0 - start.0;
    let edge = Vector2::new(edge_end.x - edge_start.x, edge_end.y - edge_start.y);
    let denom = segment.x * edge.y - segment.y * edge.x;
    let t = if denom.abs() <= 1e-12 {
        0.0
    } else {
        ((edge_start.x - start.0.x) * edge.y - (edge_start.y - start.0.y) * edge.x) / denom
    }
    .clamp(0.0, 1.0);
    (
        start.0 + segment * t,
        [
            start.1[0] + (end.1[0] - start.1[0]) * t as f32,
            start.1[1] + (end.1[1] - start.1[1]) * t as f32,
        ],
    )
}

/// Linetype scale of the contents of `insert`, see [`plane_block_scale`].
fn insert_block_scale(insert: &Insert) -> f64 {
    plane_block_scale(insert.x_scale(), insert.y_scale())
}

/// Linetype scale of block contents placed with scales `x` and `y` in the
/// block's plane: their geometric mean, so mirrored blocks draw the same
/// dashes. Exact for a uniform scale in that plane; for a non-uniform one the
/// dashes of a curve cannot follow both axes once fitted along its world
/// length, and this keeps their size between the two. The Z scale and any
/// rotation out of the block's plane are ignored: a linetype is drawn in
/// the plane of its curve.
fn plane_block_scale(x: f64, y: f64) -> f64 {
    let scale = (x * y).abs().sqrt();
    if scale.is_finite() {
        scale
    } else {
        1.0
    }
}

fn cell_transforms(insert: &Insert) -> Vec<Transform> {
    let ocs = Matrix4::from_matrix3(Matrix3::arbitrary_axis(insert.normal));
    let rotation = Matrix4::rotation_z(insert.rotation);
    let scale = Matrix4::scaling(insert.x_scale(), insert.y_scale(), insert.z_scale());
    insert
        .array_points()
        .into_iter()
        .map(|point| {
            let translation = Matrix4::translation(point.x, point.y, point.z);
            Transform::from_matrix(ocs * translation * rotation * scale)
        })
        .collect()
}

fn close_curve_gap(curves: &mut Vec<Curve>) {
    let (Some(first), Some(last)) = (curves.first(), curves.last()) else {
        return;
    };
    let start = sample_curve(first, 1);
    let end = sample_curve(last, 1);
    let start = start[0];
    let end = end[end.len() - 1];
    if (end - start).length_squared() > 1e-12 {
        curves.push(Curve::Line {
            start: end,
            end: start,
        });
    }
}

fn lw_has_bulge(poly: &LwPolyline) -> bool {
    poly.vertices
        .iter()
        .any(|vertex| vertex.bulge.abs() > 1e-10)
}

fn lwpolyline_curves(poly: &LwPolyline) -> Vec<Curve> {
    let verts = &poly.vertices;
    if verts.len() < 2 {
        return Vec::new();
    }
    let ocs = Matrix3::arbitrary_axis(poly.normal);
    let segments = if poly.is_closed && verts.len() >= 2 {
        verts.len()
    } else {
        verts.len().saturating_sub(1)
    };
    (0..segments)
        .map(|index| {
            let from = &verts[index];
            let to = &verts[(index + 1) % verts.len()];
            let curve = bulge_curve(
                Vector3::new(from.location.x, from.location.y, poly.elevation),
                Vector3::new(to.location.x, to.location.y, poly.elevation),
                from.bulge,
            );
            map_curve(curve, &|point| ocs * point)
        })
        .collect()
}

fn spline_control(flags: u8) -> bool {
    flags & crate::entities::VertexFlags::SPLINE_CONTROL.bits() != 0
}

fn polyline2d_pairs(
    poly: &crate::entities::Polyline2D,
) -> impl Iterator<Item = (&crate::entities::Vertex2D, &crate::entities::Vertex2D)> {
    let vertices = poly.vertices.iter().filter(|v| {
        !poly.flags.is_spline_fit() || !spline_control(v.flags.bits())
    });
    let first = vertices.clone().next().filter(|_| poly.is_closed());
    vertices.clone().zip(vertices.skip(1).chain(first))
        .filter(|(from, to)| !std::ptr::eq(*from, *to))
}

fn polyline2d_has_bulge(poly: &crate::entities::Polyline2D) -> bool {
    polyline2d_pairs(poly).any(|(vertex, _)| vertex.bulge.abs() > 1e-10)
}

fn polyline2d_curves(poly: &crate::entities::Polyline2D) -> Vec<Curve> {
    let ocs = Matrix3::arbitrary_axis(poly.normal);
    polyline2d_pairs(poly)
        .map(|(from, to)| {
            let curve = bulge_curve(
                Vector3::new(from.location.x, from.location.y, poly.elevation),
                Vector3::new(to.location.x, to.location.y, poly.elevation),
                from.bulge,
            );
            map_curve(curve, &|point| ocs * point)
        })
        .collect()
}

fn section_curves(vertices: &[SymbolVertex]) -> Vec<Curve> {
    (0..vertices.len().saturating_sub(1))
        .map(|index| {
            bulge_curve(
                vertices[index].point,
                vertices[index + 1].point,
                vertices[index].bulge,
            )
        })
        .collect()
}

fn pattern_continues(plinegen: bool, plot: bool, tapered: impl FnOnce() -> bool) -> bool {
    // On a plot each taper fits separately, even when PLINEGEN is on.
    if plot { plinegen && !tapered() } else { plinegen || tapered() }
}

fn shift_closed_start(points: &mut Vec<Vector3>) {
    if points.len() > 2 {
        points.pop();
        points.rotate_left(1);
        points.push(points[0]);
    }
}

fn lw_pattern_continues(poly: &LwPolyline, plot: bool) -> bool {
    pattern_continues(poly.plinegen, plot, || {
        let segments = poly.vertices.len().saturating_sub(usize::from(!poly.is_closed));
        poly.vertices.iter().take(segments).any(|v| (v.start_width.abs() - v.end_width.abs()).abs() > 1e-9)
    })
}

fn old_polyline_pattern_continues(poly: &crate::entities::Polyline2D, plot: bool) -> bool {
    let plinegen = poly.flags.bits() & crate::entities::PolylineFlags::LINETYPE_CONTINUOUS.bits() != 0;
    pattern_continues(plinegen, plot, || {
        if poly.has_own_widths() {
            polyline2d_pairs(poly).any(|(from, _)| (from.start_width.abs() - from.end_width.abs()).abs() > 1e-9)
        } else {
            (poly.start_width.abs() - poly.end_width.abs()).abs() > 1e-9
        }
    })
}

/// Whether a path has ends but no length: AutoCAD sets a dot for it, as for
/// such a LINE.
fn is_one_point(points: &[Vector3]) -> bool {
    points.len() >= 2 && points.iter().all(|point| (*point - points[0]).length_squared() <= 1e-18)
}

fn has_width(poly: &LwPolyline) -> bool {
    poly.constant_width.abs() > 1e-9
        || poly
            .vertices
            .iter()
            .any(|vertex| vertex.start_width.abs() > 1e-9 || vertex.end_width.abs() > 1e-9)
}

fn lwpolyline_points(poly: &LwPolyline) -> Vec<Vector3> {
    let verts = &poly.vertices;
    if verts.is_empty() {
        return Vec::new();
    }
    let ocs = Matrix3::arbitrary_axis(poly.normal);
    let segments = if poly.is_closed && verts.len() >= 2 {
        verts.len()
    } else {
        verts.len().saturating_sub(1)
    };
    let mut raw = Vec::new();
    for index in 0..segments {
        let from = &verts[index];
        let to = &verts[(index + 1) % verts.len()];
        let start = Vector3::new(from.location.x, from.location.y, poly.elevation);
        let end = Vector3::new(to.location.x, to.location.y, poly.elevation);
        let mut segment = tessellate_bulge(start, end, from.bulge);
        if index > 0 {
            segment.drain(..1.min(segment.len()));
        }
        raw.extend(segment);
    }
    if raw.is_empty() && verts.len() == 1 {
        raw.push(Vector3::new(
            verts[0].location.x,
            verts[0].location.y,
            poly.elevation,
        ));
    }
    raw.into_iter().map(|point| ocs * point).collect()
}

/// One sampled segment with its own endpoint widths, which may be zero.
struct WideSegment {
    samples: Vec<Vector3>,
    widths: [f64; 2],
    bulge: f64,
    /// Where an arc follows a straight run, the direction of its radius: the
    /// run ends along it, not square.
    end_radius: Option<Vector3>,
}

impl WideSegment {
    fn new(start: Vector3, end: Vector3, bulge: f64, start_width: f64, end_width: f64) -> Self {
        Self {
            samples: tessellate_bulge(start, end, bulge),
            widths: [start_width.abs(), end_width.abs()],
            bulge,
            end_radius: None,
        }
    }

    /// Ends a straight run along the radius at which the arc `next` starts.
    fn end_on(&mut self, next: WideEnd) {
        let Some(last) = self.end(true) else { return; };
        if last.curved || !next.curved || (last.point - next.point).length_squared() > 1e-18 {
            return;
        }
        // The ends of a run that meets the radius almost lengthwise would
        // reach far away; where AutoCAD stops is not measured.
        let reach = last.tangent.dot(&next.tangent).abs();
        let shift = last.offset.length() * (1.0 - reach * reach).max(0.0).sqrt() / reach.max(1e-12);
        if reach >= 0.1 && shift < self.chord().length() {
            self.end_radius = Some(Vector3::UNIT_Z.cross(&next.tangent));
        }
    }

    fn end(&self, last: bool) -> Option<WideEnd> {
        let len = self.samples.len();
        if len < 2 {
            return None;
        }
        let [a, b] = if last {
            [self.samples[len - 2], self.samples[len - 1]]
        } else {
            [self.samples[0], self.samples[1]]
        };
        let direction = (b - a).normalize();
        if direction.length_squared() < 1e-18 {
            return None;
        }
        let chord = self.samples[len - 1] - self.samples[0];
        let half_sweep = 2.0 * self.bulge.atan();
        let tangent = Matrix3::rotation_z(if last { half_sweep } else { -half_sweep })
            * chord.normalize();
        let normal = Vector3::UNIT_Z.cross(&tangent);
        Some(WideEnd {
            point: if last { b } else { a },
            offset: normal * (self.widths[usize::from(last)] * 0.5),
            taper: normal * ((self.widths[1] - self.widths[0]) * 0.5 / chord.length()),
            tangent,
            curved: self.bulge.abs() > 1e-10,
        })
    }

    fn chord(&self) -> Vector3 {
        self.samples[self.samples.len() - 1] - self.samples[0]
    }

    /// How much longer the outer edge is than the middle line.
    fn outer_edge(&self) -> f64 {
        let chord = self.chord().length();
        if self.bulge.abs() <= 1e-10 || chord <= 1e-9 {
            return 1.0;
        }
        let radius = chord * 0.5 / (2.0 * self.bulge.atan()).sin().abs();
        1.0 + self.widths[0].max(self.widths[1]) * 0.5 / radius
    }

    fn has_band(&self) -> bool {
        self.widths.iter().any(|&width| width > 1e-9) && self.chord().length_squared() > 1e-18
    }

    /// Left and right edge at a fraction of the segment, square to the run
    /// or the arc there.
    fn edge(&self, at: f64) -> [Vector3; 2] {
        let chord = self.chord();
        let half_sweep = 2.0 * self.bulge.atan();
        let (point, tangent) = if self.bulge.abs() > 1e-10 {
            let turned = Matrix3::rotation_z(half_sweep * (at - 1.0)) * chord;
            (turned * ((half_sweep * at).sin() / half_sweep.sin()),
                Matrix3::rotation_z(half_sweep * (2.0 * at - 1.0)) * chord)
        } else {
            (chord * at, chord)
        };
        let [from, to] = self.widths;
        let point = self.samples[0] + point;
        let side = Vector3::UNIT_Z.cross(&tangent.normalize()) * ((from + (to - from) * at) * 0.5);
        let edge = [point + side, point - side];
        let Some(radius) = self.end_radius.filter(|_| at >= 1.0 - 1e-12) else { return edge; };
        let start = self.edge(0.0);
        [0, 1].map(|i| {
            let along = edge[i] - start[i];
            let cross = along.cross(&radius).z;
            if cross.abs() <= 1e-12 { edge[i] } else { edge[i] + along * ((point - edge[i]).cross(&radius).z / cross) }
        })
    }

    /// Triangle pairs between two fractions of the segment. The outer edge
    /// of an arc stays within `tolerance`, or takes steps of two degrees.
    fn band(&self, from: f64, to: f64, tolerance: Option<f64>) -> impl Iterator<Item = [Vector3; 6]> + '_ {
        let sweep = 4.0 * self.bulge.atan().abs();
        let steps = if sweep > 4e-10 {
            let radius = self.chord().length() * 0.5 / (sweep * 0.5).sin().abs() + self.widths[0].max(self.widths[1]) * 0.5;
            let step = tolerance.map_or(2.0_f64.to_radians(), |tolerance| {
                (2.0 * (1.0 - tolerance / radius).clamp(-1.0, 1.0).acos())
                    .clamp(0.25_f64.to_radians(), 10.0_f64.to_radians())
            });
            (sweep * (to - from) / step).ceil().max(1.0) as usize
        } else {
            1
        };
        let mut last = self.edge(from);
        (1..=steps).map(move |step| {
            let next = self.edge(from + (to - from) * step as f64 / steps as f64);
            let [a_left, a_right] = std::mem::replace(&mut last, next);
            let [b_left, b_right] = next;
            [a_left, b_left, b_right, a_left, b_right, a_right]
        })
    }
}

#[derive(Clone, Copy)]
struct WideEnd {
    point: Vector3,
    offset: Vector3,
    taper: Vector3,
    tangent: Vector3,
    curved: bool,
}

/// The outer wedge where two straight runs meet: they are mitred. An arc
/// starts and ends on its radius, and joins nothing (but see
/// [`WideSegment::end_on`]).
fn wide_corner(last: WideEnd, next: WideEnd) -> ([Vector3; 6], usize) {
    let mut triangles = [Vector3::ZERO; 6];
    if (last.point - next.point).length_squared() > 1e-18 {
        return (triangles, 0);
    }
    // No wedge longer than about ten half widths: where AutoCAD gives up on
    // a tight turn is not measured.
    if last.curved || next.curved || last.tangent.dot(&next.tangent) < -0.98 {
        return (triangles, 0);
    }
    let turn = last.offset.cross(&next.offset).z;
    if turn.abs() <= 1e-12 {
        return (triangles, 0);
    }
    let side = -turn.signum();
    let a = last.point + last.offset * side;
    let b = next.point + next.offset * side;
    let [left, right] = if turn > 0.0 { [a, b] } else { [b, a] };
    triangles[..3].copy_from_slice(&[last.point, left, right]);
    // Join the two actual outside edges, not the segment centerlines.
    let d = last.tangent + last.taper * side;
    let e = next.tangent + next.taper * side;
    let cross = d.cross(&e).z;
    if cross.abs() > 1e-12 {
        let distance = (b - a).cross(&e).z / cross;
        let next_distance = (b - a).cross(&d).z / cross;
        if distance > 0.0 && next_distance < 0.0 {
            triangles[3..].copy_from_slice(&[left, a + d * distance, right]);
            return (triangles, 6);
        }
    }
    (triangles, 3)
}

/// The sampled pieces of `poly` in the plane of the polyline.
fn lwpolyline_wide_segments(poly: &LwPolyline) -> impl Iterator<Item = WideSegment> + '_ {
    let verts = &poly.vertices;
    let segments = match verts.len() {
        0 | 1 => 0,
        count if poly.is_closed => count,
        count => count - 1,
    };
    let own_widths = verts.iter().any(|v| v.start_width != 0.0 || v.end_width != 0.0);
    (0..segments).map(move |index| {
        let from = &verts[index];
        let to = &verts[(index + 1) % verts.len()];
        let (start_width, end_width) = if own_widths {
            (from.start_width, from.end_width)
        } else {
            (poly.constant_width, poly.constant_width)
        };
        let start = Vector3::new(from.location.x, from.location.y, poly.elevation);
        let end = Vector3::new(to.location.x, to.location.y, poly.elevation);
        WideSegment::new(start, end, from.bulge, start_width, end_width)
    })
}

struct WidePolyline {
    points: Vec<Vector3>,
    widths: Vec<(f64, f64)>,
    breaks: Vec<usize>,
    segments: Vec<WideSegment>,
    joins: Vec<(usize, WideEnd, WideEnd)>,
    ocs: Matrix3,
    placement: Transform,
}

fn wide_polyline(
    mut segments: impl Iterator<Item = WideSegment>,
    normal: Vector3,
    closed: bool,
    restart: bool,
    next: bool,
    transform: &Transform,
) -> WidePolyline {
    let ocs = Matrix3::arbitrary_axis(normal);
    let world = |p: Vector3| transform.apply(ocs * p);
    let mut band = WidePolyline {
        points: Vec::new(), widths: Vec::new(), breaks: Vec::new(), segments: Vec::new(), joins: Vec::new(),
        ocs, placement: *transform,
    };
    let mut first = None;
    let mut previous = None;
    let shifted = if next { segments.next() } else { None };
    for segment in segments.chain(shifted) {
        let steps = segment.samples.len().saturating_sub(1);
        let [start_width, end_width] = segment.widths;
        if restart {
            band.breaks.push(steps);
        }
        let width = |index| {
            start_width + (end_width - start_width) * (index as f64 / steps as f64)
        };
        band.widths.extend((0..steps).map(|i| (width(i), width(i + 1))));
        let start = segment.end(false);
        if first.is_none() {
            first = start;
        }
        if let (Some(last), Some(next)) = (previous, start) {
            band.joins.push((band.widths.len() - steps, last, next));
            if let Some(run) = band.segments.last_mut() {
                run.end_on(next);
            }
        }
        previous = segment.end(true);
        let skip = usize::from(!band.points.is_empty());
        band.points.extend(segment.samples.iter().copied().skip(skip).map(world));
        band.segments.push(segment);
    }
    if closed {
        if let (Some(last), Some(next)) = (previous, first) {
            band.joins.push((band.widths.len(), last, next));
            if let Some(run) = band.segments.last_mut() {
                run.end_on(next);
            }
        }
    }
    band
}

fn polyline2d_has_width(poly: &crate::entities::Polyline2D) -> bool {
    poly.start_width.abs() > 1e-9
        || poly.end_width.abs() > 1e-9
        || poly
            .vertices
            .iter()
            .any(|vertex| vertex.start_width.abs() > 1e-9 || vertex.end_width.abs() > 1e-9)
}

/// [`lwpolyline_wide_segments`] for a 2D polyline.
fn polyline2d_wide_segments(
    poly: &crate::entities::Polyline2D,
) -> impl Iterator<Item = WideSegment> + '_ {
    let own_widths = poly.has_own_widths();
    polyline2d_pairs(poly).map(move |(from, to)| {
        let (start_width, end_width) = if own_widths {
            (from.start_width, from.end_width)
        } else {
            (poly.start_width, poly.end_width)
        };
        let start = Vector3::new(from.location.x, from.location.y, poly.elevation);
        let end = Vector3::new(to.location.x, to.location.y, poly.elevation);
        WideSegment::new(start, end, from.bulge, start_width, end_width)
    })
}

fn polyline2d_points(poly: &crate::entities::Polyline2D) -> Vec<Vector3> {
    let ocs = Matrix3::arbitrary_axis(poly.normal);
    let mut raw = Vec::new();
    for (index, (from, to)) in polyline2d_pairs(poly).enumerate() {
        let start = Vector3::new(from.location.x, from.location.y, poly.elevation);
        let end = Vector3::new(to.location.x, to.location.y, poly.elevation);
        let mut segment = tessellate_bulge(start, end, from.bulge);
        if index > 0 {
            segment.drain(..1.min(segment.len()));
        }
        raw.extend(segment);
    }
    raw.into_iter().map(|point| ocs * point).collect()
}

pub(crate) fn tessellate_bulge(start: Vector3, end: Vector3, bulge: f64) -> Vec<Vector3> {
    tessellate_bulge_stepped(start, end, bulge, 10.0, 128)
}

/// [`tessellate_bulge`] at `step_degrees` per segment, at most `max_steps`.
pub(crate) fn tessellate_bulge_stepped(
    start: Vector3,
    end: Vector3,
    bulge: f64,
    step_degrees: f64,
    max_steps: usize,
) -> Vec<Vector3> {
    if bulge.abs() < 1e-10 {
        return vec![start, end];
    }
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let chord = (dx * dx + dy * dy).sqrt();
    if chord < 1e-10 {
        return vec![start];
    }
    let bulge_sq = bulge * bulge;
    let radius = chord * (1.0 + bulge_sq) / (4.0 * bulge.abs());
    let offset = chord * (1.0 - bulge_sq) / (4.0 * bulge);
    let mid_x = (start.x + end.x) / 2.0;
    let mid_y = (start.y + end.y) / 2.0;
    let center_x = mid_x + (-dy / chord) * offset;
    let center_y = mid_y + (dx / chord) * offset;
    let start_angle = (start.y - center_y).atan2(start.x - center_x);
    let end_angle = (end.y - center_y).atan2(end.x - center_x);
    let mut sweep = end_angle - start_angle;
    if bulge > 0.0 && sweep < 0.0 {
        sweep += std::f64::consts::TAU;
    } else if bulge < 0.0 && sweep > 0.0 {
        sweep -= std::f64::consts::TAU;
    }
    let steps = ((sweep.abs() / step_degrees.to_radians()).ceil() as usize).clamp(2, max_steps);
    (0..=steps)
        .map(|step| {
            let angle = start_angle + sweep * step as f64 / steps as f64;
            Vector3::new(
                center_x + radius * angle.cos(),
                center_y + radius * angle.sin(),
                start.z,
            )
        })
        .collect()
}

fn box_corners(min: Vector3, max: Vector3) -> [Vector3; 8] {
    [
        Vector3::new(min.x, min.y, min.z),
        Vector3::new(max.x, min.y, min.z),
        Vector3::new(max.x, max.y, min.z),
        Vector3::new(min.x, max.y, min.z),
        Vector3::new(min.x, min.y, max.z),
        Vector3::new(max.x, min.y, max.z),
        Vector3::new(max.x, max.y, max.z),
        Vector3::new(min.x, max.y, max.z),
    ]
}

fn box_edges(corners: &[Vector3; 8]) -> [[Vector3; 2]; 12] {
    let edge = |a: usize, b: usize| [corners[a], corners[b]];
    [
        edge(0, 1),
        edge(1, 2),
        edge(2, 3),
        edge(3, 0),
        edge(4, 5),
        edge(5, 6),
        edge(6, 7),
        edge(7, 4),
        edge(0, 4),
        edge(1, 5),
        edge(2, 6),
        edge(3, 7),
    ]
}

struct SymbolVertex {
    point: Vector3,
    bulge: f64,
    label: String,
    label_offset: Vector3,
}

fn section_vertices(symbol: &crate::entities::SectionSymbol) -> Vec<SymbolVertex> {
    if !symbol.points.is_empty() {
        return symbol
            .points
            .iter()
            .map(|point| SymbolVertex {
                point: point.point,
                bulge: point.bulge,
                label: point.label.clone(),
                label_offset: point.label_offset,
            })
            .collect();
    }
    if symbol.end_a == [0.0; 2] && symbol.end_b == [0.0; 2] {
        return Vec::new();
    }
    vec![
        SymbolVertex {
            point: Vector3::new(symbol.end_a[0], symbol.end_a[1], 0.0),
            bulge: 0.0,
            label: symbol.label.clone(),
            label_offset: Vector3::ZERO,
        },
        SymbolVertex {
            point: Vector3::new(symbol.end_b[0], symbol.end_b[1], 0.0),
            bulge: 0.0,
            label: String::new(),
            label_offset: Vector3::ZERO,
        },
    ]
}

fn section_path(vertices: &[SymbolVertex]) -> Vec<Vector3> {
    let mut path = Vec::new();
    for index in 0..vertices.len().saturating_sub(1) {
        let mut segment = tessellate_bulge(
            vertices[index].point,
            vertices[index + 1].point,
            vertices[index].bulge,
        );
        if index > 0 {
            segment.drain(..1.min(segment.len()));
        }
        path.extend(segment);
    }
    path
}

fn take_length(points: &[Vector3], length: f64, from_end: bool) -> Vec<Vector3> {
    if points.len() < 2 || length <= 1e-9 {
        return Vec::new();
    }
    let owned: Vec<Vector3> = if from_end {
        points.iter().rev().copied().collect()
    } else {
        points.to_vec()
    };
    let mut taken = vec![owned[0]];
    let mut remaining = length;
    for pair in owned.windows(2) {
        let delta = pair[1] - pair[0];
        let span = delta.length();
        if span <= 1e-12 {
            continue;
        }
        if remaining <= span {
            taken.push(pair[0] + delta * (remaining / span));
            break;
        }
        taken.push(pair[1]);
        remaining -= span;
    }
    if from_end {
        taken.reverse();
    }
    taken
}

fn path_side(path: &[Vector3], at_end: bool) -> Option<Vector3> {
    let (start, end) = if at_end {
        let end = *path.last()?;
        let start = *path.get(path.len().saturating_sub(2))?;
        (start, end)
    } else {
        (*path.first()?, *path.get(1)?)
    };
    let delta = end - start;
    let length = delta.length();
    if length <= 1e-12 {
        return None;
    }
    let tangent = delta * (1.0 / length);
    Some(Vector3::new(-tangent.y, tangent.x, 0.0))
}

fn arrow_triangle(origin: Vector3, direction: Vector3, size: f64) -> Vec<Vector3> {
    let tangent = Vector3::new(direction.y, -direction.x, 0.0);
    let half = size * 0.3;
    vec![
        origin + direction * size,
        origin + tangent * half,
        origin - tangent * half,
    ]
}

fn closed_chain(points: &[Vector3]) -> Option<Vec<Vector3>> {
    if points.len() < 2 {
        return None;
    }
    let mut chain = points.to_vec();
    if points.len() >= 3 {
        let first = points[0];
        let last = *points.last().unwrap();
        if (first - last).length_squared() > 1e-12 {
            chain.push(first);
        }
    }
    Some(chain)
}

pub(crate) fn kind_of(entity: &EntityType) -> &'static str {
    match entity {
        EntityType::Point(_) => "Point",
        EntityType::Line(_) => "Line",
        EntityType::Circle(_) => "Circle",
        EntityType::Arc(_) => "Arc",
        EntityType::Ellipse(_) => "Ellipse",
        EntityType::Polyline(_) => "Polyline",
        EntityType::Polyline2D(_) => "Polyline2D",
        EntityType::Polyline3D(_) => "Polyline3D",
        EntityType::LwPolyline(_) => "LwPolyline",
        EntityType::Text(_) => "Text",
        EntityType::MText(_) => "MText",
        EntityType::Spline(_) => "Spline",
        EntityType::Helix(_) => "Helix",
        EntityType::Dimension(_) => "Dimension",
        EntityType::Hatch(_) => "Hatch",
        EntityType::Solid(_) => "Solid",
        EntityType::Face3D(_) => "Face3D",
        EntityType::Insert(_) => "Insert",
        EntityType::Block(_) => "Block",
        EntityType::BlockEnd(_) => "BlockEnd",
        EntityType::Ray(_) => "Ray",
        EntityType::XLine(_) => "XLine",
        EntityType::Viewport(_) => "Viewport",
        EntityType::AttributeDefinition(_) => "AttributeDefinition",
        EntityType::AttributeEntity(_) => "AttributeEntity",
        EntityType::Leader(_) => "Leader",
        EntityType::MultiLeader(_) => "MultiLeader",
        EntityType::MLine(_) => "MLine",
        EntityType::Mesh(_) => "Mesh",
        EntityType::RasterImage(_) => "RasterImage",
        EntityType::Solid3D(_) => "Solid3D",
        EntityType::Region(_) => "Region",
        EntityType::Body(_) => "Body",
        EntityType::Surface(_) => "Surface",
        EntityType::Table(_) => "Table",
        EntityType::Tolerance(_) => "Tolerance",
        EntityType::PolyfaceMesh(_) => "PolyfaceMesh",
        EntityType::Wipeout(_) => "Wipeout",
        EntityType::Shape(_) => "Shape",
        EntityType::Underlay(_) => "Underlay",
        EntityType::Seqend(_) => "Seqend",
        EntityType::Ole2Frame(_) => "Ole2Frame",
        EntityType::PolygonMesh(_) => "PolygonMesh",
        EntityType::Light(_) => "Light",
        EntityType::SectionSymbol(_) => "SectionSymbol",
        EntityType::ViewBorder(_) => "ViewBorder",
        EntityType::Extended(extended) => match &extended.data {
            crate::entities::ExtendedEntityData::Camera { .. } => "Camera",
            crate::entities::ExtendedEntityData::SectionObject(_) => "SectionObject",
            crate::entities::ExtendedEntityData::ArcAlignedText(_) => "ArcAlignedText",
            crate::entities::ExtendedEntityData::RemoteText(_) => "RemoteText",
            crate::entities::ExtendedEntityData::GeoPositionMarker(_) => "GeoPositionMarker",
            crate::entities::ExtendedEntityData::CoordinationModel(_) => "CoordinationModel",
            crate::entities::ExtendedEntityData::PointCloud(_) => "PointCloud",
            crate::entities::ExtendedEntityData::PointCloudEx(_) => "PointCloudEx",
            crate::entities::ExtendedEntityData::Proxy(_) => "Proxy",
            crate::entities::ExtendedEntityData::OleFrame(_) => "OleFrame",
            crate::entities::ExtendedEntityData::LayoutPrintConfig(_) => "LayoutPrintConfig",
            crate::entities::ExtendedEntityData::Format(_) => "Format",
            crate::entities::ExtendedEntityData::Legacy(_) => "Legacy",
            crate::entities::ExtendedEntityData::DynamicBlock(_) => "DynamicBlock",
            crate::entities::ExtendedEntityData::RegisteredClass(_) => "RegisteredClass",
            #[cfg(feature = "aec")]
            crate::entities::ExtendedEntityData::Aec(_) => "Aec",
            #[cfg(feature = "arch")]
            crate::entities::ExtendedEntityData::Arch(_) => "Arch",
            #[cfg(feature = "mep")]
            crate::entities::ExtendedEntityData::Mep(_) => "MEP",
            #[cfg(feature = "civil")]
            crate::entities::ExtendedEntityData::Civil(_) => "Civil",
            #[cfg(feature = "mechanical")]
            crate::entities::ExtendedEntityData::Mechanical(_) => "Mechanical",
            #[cfg(feature = "plant")]
            crate::entities::ExtendedEntityData::Plant(_) => "Plant",
            #[cfg(feature = "map")]
            crate::entities::ExtendedEntityData::Map(_) => "Map",
            #[cfg(feature = "raster")]
            crate::entities::ExtendedEntityData::Raster(_) => "Raster",
        },
        EntityType::Unknown(_) => "Unknown",
    }
}

/// Kinds whose only picture is still an extents box. Phase 8 leaves this empty.
pub const FALLBACK_KINDS: &[&str] = &[];

/// `true` when the MTEXT holds no visible character once its formatting
/// codes are removed.
/// The MTEXT's line direction and up direction in its plane.
fn mtext_text_axes(mtext: &crate::entities::MText) -> (Vector3, Vector3) {
    let normal = if mtext.normal.length_squared() > 1e-20 {
        mtext.normal.normalize()
    } else {
        Vector3::UNIT_Z
    };
    let raw_x = mtext.x_direction();
    let projected = raw_x - normal * raw_x.dot(&normal);
    let x_axis = if projected.length_squared() > 1e-20 {
        projected.normalize()
    } else {
        (Matrix3::arbitrary_axis(normal) * Vector3::UNIT_X).normalize()
    };
    (x_axis, normal.cross(&x_axis).normalize())
}

fn mtext_is_blank(mtext: &crate::entities::MText) -> bool {
    crate::entities::mtext_format::parse_mtext(&mtext.value, true)
        .to_plain_text()
        .trim()
        .is_empty()
}

/// Draw a [`GlyphRun`](super::scene::GlyphRun) with the built-in stroke font
/// ([`acadrust_shx`](super::acadrust_shx)). The strokes use the run's anchor,
/// axes, height, width factor, oblique angle and justification. They are
/// hairlines on an empty layer name, coloured like the run.
///
/// A viewer that cannot rasterise TrueType, or has not been given the font
/// named by [`GlyphRun::font`](super::scene::GlyphRun::font), can use this
/// instead of dropping the text.
pub fn glyph_run_strokes(run: &super::scene::GlyphRun) -> Vec<Stroke> {
    let label = super::text_draw::GlyphLabel {
        text: &run.text,
        shape_number: None,
        insertion: Vector3::ZERO,
        alignment: Vector3::ZERO,
        use_alignment: false,
        height: run.height,
        rotation: 0.0,
        width_factor: run.width_factor,
        oblique: run.oblique,
        horizontal: run.horizontal,
        vertical: run.vertical,
        normal: Vector3::UNIT_Z,
        backward: run.backward,
        upside_down: run.upside_down,
        lines: &[],
    };
    // One style for the whole run, shared by its strokes.
    let style = std::sync::Arc::new(super::scene::Style {
        layer: String::new(),
        aci7: run.aci7,
        aci: run.aci,
        rgb: run.rgb,
        opacity: run.opacity,
        lineweight_mm: 0.0,
        cosmetic: true,
        sheet: false,
    });
    let mut strokes = Vec::new();
    for chain in super::text_draw::place_label(&super::stroke_font::font(), &label) {
        let points: Vec<Vector3> = chain
            .iter()
            .map(|point| run.anchor + run.axis_x * point.x + run.axis_y * point.y)
            .collect();
        emit_chain(
            &mut strokes,
            &points,
            &[],
            std::sync::Arc::clone(&style),
            run.source.clone(),
            DrawPath::Dedicated,
            None,
        );
    }
    strokes
}

/// The colour a shaded triangle has at a point of it.
fn colour_at(point: Vector3, corner: &[Vector3], rgb: &[[u8; 3]]) -> [u8; 3] {
    let weight = triangle_weights(point, corner);
    std::array::from_fn(|channel| {
        let value: f64 = (0..3).map(|i| weight[i] * f64::from(rgb[i][channel])).sum();
        value.round().clamp(0.0, 255.0) as u8
    })
}

fn triangle_weights(point: Vector3, corner: &[Vector3]) -> [f64; 3] {
    let (a, b) = (corner[1] - corner[0], corner[2] - corner[0]);
    let p = point - corner[0];
    let (aa, ab, bb) = (a.dot(&a), a.dot(&b), b.dot(&b));
    let (pa, pb) = (p.dot(&a), p.dot(&b));
    let det = aa * bb - ab * ab;
    if det.abs() <= aa * bb * 1e-12 {
        return [1.0, 0.0, 0.0];
    }
    let v = (bb * pa - ab * pb) / det;
    let w = (aa * pb - ab * pa) / det;
    [1.0 - v - w, v, w]
}

#[cfg(test)]
mod tests {
    use super::{align_normals_to_triangles, find_font_file, transform_normals};
    use crate::types::{Transform, Vector3};

    #[test]
    fn normal_alignment_uses_all_three_vertex_normals() {
        let triangle = [Vector3::ZERO, Vector3::UNIT_X, Vector3::UNIT_Y];
        let normals = [
            Vector3::new(-0.6, 0.0, -0.8),
            Vector3::new(0.6, 0.0, 0.8),
            Vector3::UNIT_Z,
        ];
        // A wide curved triangle can have one corner normal opposing its
        // winding while the interpolated normal at its center agrees.
        for offset in 0..3 {
            let ordered: Vec<_> = (0..3).map(|i| normals[(i + offset) % 3]).collect();
            assert_eq!(
                align_normals_to_triangles(&triangle, ordered.clone()),
                ordered,
            );
            let reversed: Vec<_> = ordered.iter().map(|normal| -*normal).collect();
            assert_eq!(align_normals_to_triangles(&triangle, reversed), ordered);
        }
    }

    #[test]
    fn mirrored_transform_keeps_normals_aligned_with_face_winding() {
        let transform = Transform::from_scaling(Vector3::new(-1.0, 1.0, 1.0));
        let transformed = transform_normals(&transform, &[Vector3::UNIT_Z]);
        assert_eq!(transformed, vec![-Vector3::UNIT_Z]);
    }

    #[test]
    fn font_lookup_retries_an_absolute_path_by_basename() {
        let root = std::env::temp_dir().join(format!(
            "acadrust-render-font-lookup-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let expected = root.join("mini.shx");
        std::fs::write(&expected, b"font").unwrap();
        let missing_path = root.join("other-machine").join("mini.shx");
        let found = find_font_file(
            std::slice::from_ref(&root),
            &missing_path.to_string_lossy(),
            &["shp", "shx", ""],
        );
        assert_eq!(found, Some(expected));
        std::fs::remove_file(root.join("mini.shx")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}
