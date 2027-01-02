//! Record-bound input and output for sheet compilation.

use std::sync::Arc;

use crate::entities::{
    AttachmentPoint, DrawingDirection, LineSpacingStyle, MTextColumnData, TextHorizontalAlignment,
    TextVerticalAlignment,
};
use crate::types::{Handle, Vector2, Vector3};
use crate::CadDocument;

use super::{Scene, Style};

/// Caller-assigned identity of a drawing, including the root drawing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DrawingId(pub u32);

/// Handles are local to the drawing that stores the record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RecordId {
    pub drawing: DrawingId,
    pub handle: Handle,
}

/// The drawing supplied for one or more references.
#[derive(Clone, Copy)]
pub enum DrawingInput<'a> {
    Bytes(&'a [u8]),
    Document(&'a CadDocument),
}

/// Supplies resources by record. Answers must be stable within a compile.
pub trait SheetResources {
    /// `record` is an xref block record, not the insert that places it.
    fn xref(&self, record: RecordId) -> Option<DrawingId>;
    /// Supplies the drawing identified by `xref`. The root is not requested.
    fn drawing(&self, id: DrawingId) -> Option<DrawingInput<'_>>;
    /// Encoded bytes for an image definition, not a raster placement.
    /// Called only when compiling textured triangles.
    fn image(&self, record: RecordId) -> Option<&[u8]>;
}

/// Limits on distinct external drawings and external steps on one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XrefLimits {
    pub max_drawings: usize,
    pub max_depth: usize,
}

impl Default for XrefLimits {
    fn default() -> Self {
        Self {
            max_drawings: super::xref::MAX_DRAWINGS,
            max_depth: super::xref::MAX_DEPTH,
        }
    }
}

/// Additional options for [`super::compile_with`].
pub struct SheetOptions<'a> {
    pub root: DrawingId,
    /// `None` supplies no external resources, rather than enabling path lookup.
    pub resources: Option<&'a dyn SheetResources>,
    pub xref_limits: XrefLimits,
    /// Include omissions caused by layer visibility or plot settings.
    pub list_hidden: bool,
    /// At a viewport with a boundary of its own, leave a stroke uncut where its
    /// plotted width reaches the boundary, also one whose middle lies outside: a
    /// plot cuts such ink along the boundary and keeps the part within. The
    /// caller then cuts it with [`ViewportShowing::boundary`].
    pub keep_overhang: bool,
    pub text: TextMode,
    pub fills: FillMode,
    pub pictures: PictureMode,
}

impl Default for SheetOptions<'_> {
    fn default() -> Self {
        Self {
            root: DrawingId(0),
            resources: None,
            xref_limits: XrefLimits::default(),
            list_hidden: false,
            keep_overhang: false,
            text: TextMode::Draw,
            fills: FillMode::Triangles,
            pictures: PictureMode::Triangles,
        }
    }
}

/// A limit prevented the compiler from drawing the whole sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CompileLimit {
    XrefDrawings { record: RecordId, limit: usize },
    XrefDepth { record: RecordId, limit: usize },
    BlockDepth { record: RecordId, limit: usize },
    Vertices { limit: usize },
}

/// Where on the output an object is seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Showing {
    Model,
    Paper,
    Viewport(RecordId),
}

/// Zero-based cell coordinates; a single placement is cell (0, 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ArrayCell {
    pub row: u32,
    pub column: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InstanceKind {
    Block,
    Xref { drawing: DrawingId },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InstanceStep {
    pub insert: RecordId,
    pub block: RecordId,
    pub kind: InstanceKind,
    pub cell: ArrayCell,
}

/// The showing, outermost-first placement chain, and source of a primitive.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Provenance {
    pub showing: Showing,
    pub instances: Arc<[InstanceStep]>,
    /// Entity that owns the picture, e.g. a dimension or an attribute's insert.
    pub object: RecordId,
    /// Stored record that produced the primitive, if it was not generated.
    pub record: Option<RecordId>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FillMode {
    #[default]
    Triangles,
    Outlines,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillRule {
    EvenOdd,
    NonZero,
}

/// One planar filled shape. Rings are implicitly closed and include holes.
#[derive(Debug, Clone, PartialEq)]
pub struct OutlineFill {
    pub order: u32,
    pub style: Arc<Style>,
    pub background: bool,
    pub rule: FillRule,
    pub rings: Vec<Vec<Vector3>>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PictureMode {
    #[default]
    Triangles,
    /// Output geometry and appearance without looking up or decoding images.
    Placements,
}

/// The image adjustments to apply before compositing a raster placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PictureAppearance {
    pub brightness: u8,
    pub contrast: u8,
    pub fade: u8,
    pub transparency: bool,
    /// Paper colour for a caller flattening onto a blank sheet. It is not
    /// baked into the RGBA buffer: drawing ink may be behind the image.
    pub background: [u8; 3],
}

impl PictureAppearance {
    /// Adjust decoded RGBA in place, returning the uniform fade opacity to
    /// apply in addition to the resulting per-pixel alpha.
    pub fn apply(self, rgba: &mut [[u8; 4]]) -> f32 {
        let shift = (f32::from(self.brightness) - 50.0) / 50.0;
        let gain = f32::from(self.contrast) / 50.0;
        let adjust_rgb = shift != 0.0 || gain != 1.0;
        if adjust_rgb || !self.transparency {
            for pixel in rgba {
                if adjust_rgb {
                    for channel in &mut pixel[..3] {
                        let value = f32::from(*channel) / 255.0;
                        let adjusted = ((value - 0.5) * gain + 0.5 + shift * 0.5).clamp(0.0, 1.0);
                        *channel = (adjusted * 255.0).round() as u8;
                    }
                }
                if !self.transparency {
                    pixel[3] = 255;
                }
            }
        }
        self.opacity()
    }

    pub(super) fn opacity(self) -> f32 {
        1.0 - (f32::from(self.fade) / 100.0).clamp(0.0, 1.0)
    }
}

/// An uncut raster placement without decoded pixels. The map starts at the
/// top-left corner and the axes span the full width and height of the image.
#[derive(Debug, Clone, PartialEq)]
pub struct PicturePlacement {
    pub order: u32,
    pub definition: Option<RecordId>,
    pub origin: Vector3,
    pub axis_x: Vector3,
    pub axis_y: Vector3,
    /// Width and height in pixels as stored in the drawing, not the file header.
    pub size: Vector2,
    pub appearance: PictureAppearance,
    pub clips: Arc<[ClipBoundary]>,
}

/// Viewport content, even when the border is not drawn.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewportShowing {
    pub record: RecordId,
    pub boundary: ClipBoundary,
    pub projection: ViewportProjection,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ViewportProjection {
    /// Model point `(x, y, z)` maps to `origin + x*axis_x + y*axis_y + z*axis_z`.
    Plan {
        origin: Vector3,
        axis_x: Vector3,
        axis_y: Vector3,
        axis_z: Vector3,
    },
    NonPlan,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Diagnostic {
    pub source: Provenance,
    pub entity_kind: &'static str,
    pub kind: DiagnosticKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ResourceKind {
    Xref,
    Image,
    Underlay,
    Font,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DiagnosticKind {
    LayerOff,
    LayerFrozen,
    LayerNotPlotted,
    ViewportLayerFrozen,
    Invisible,
    AnnotativeScale,
    OutsideClip,
    Empty,
    NotShown,
    MissingResource { kind: ResourceKind, record: RecordId },
    UnreadableResource { kind: ResourceKind, record: RecordId },
    XrefUnloaded,
    XrefCycle,
    XrefOverlay,
    Unsupported,
    ExtentsStandIn,
    HatchSolidStandIn,
    FontStandIn,
    MissingGlyph(char),
    GeometryStandIn,
    ClipStandIn,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TextMode {
    #[default]
    Draw,
    Defer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipSense {
    KeepInside,
    KeepOutside,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipSource {
    Viewport(RecordId),
    Insert(RecordId),
    Entity(RecordId),
}

/// A predicate to apply in scene XY coordinates. The ring is implicitly closed.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipBoundary {
    pub source: ClipSource,
    pub sense: ClipSense,
    pub polygon: Arc<[Vector2]>,
}

/// Maps a text-local point `(x, y, z)` to `origin + x*axis_x + y*axis_y + z*axis_z`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextTransform {
    pub origin: Vector3,
    pub axis_x: Vector3,
    pub axis_y: Vector3,
    pub axis_z: Vector3,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TextContent {
    SingleLine(SingleLineText),
    Paragraph(ParagraphText),
}

#[derive(Debug, Clone, PartialEq)]
pub struct SingleLineText {
    pub value: String,
    pub height: f64,
    pub width_factor: f64,
    pub oblique: f64,
    pub horizontal: TextHorizontalAlignment,
    pub vertical: TextVerticalAlignment,
    /// Second alignment point relative to the insertion point and text axes.
    pub alignment_point: Vector3,
    pub backward: bool,
    pub upside_down: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParagraphText {
    pub value: String,
    pub height: f64,
    pub rectangle_width: f64,
    pub measured_width: f64,
    pub measured_height: f64,
    pub attachment: AttachmentPoint,
    pub direction: DrawingDirection,
    pub line_spacing_style: LineSpacingStyle,
    pub line_spacing_factor: f64,
    pub columns: Option<MTextColumnData>,
    pub background: Option<TextBackground>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextBackground {
    pub use_sheet_background: bool,
    /// The color number, as in [`Style::aci`].
    pub aci: Option<u8>,
    pub rgb: [u8; 3],
    pub opacity: f32,
    pub scale: f64,
    pub frame: bool,
}

/// Requested text style and fonts, without substitutions.
#[derive(Debug, Clone, PartialEq)]
pub struct TextFont {
    pub style_name: String,
    pub primary: String,
    pub companion: Option<String>,
    pub fixed_height: f64,
    pub width_factor: f64,
    pub oblique: f64,
    pub vertical: bool,
    pub backward: bool,
    pub upside_down: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextItem {
    pub order: u32,
    pub record: Option<RecordId>,
    pub content: TextContent,
    pub transform: TextTransform,
    pub font: TextFont,
    pub style: Arc<Style>,
    pub clips: Arc<[ClipBoundary]>,
}

/// A compiled sheet and the record-bound information behind its display list.
#[derive(Debug)]
pub struct CompiledSheet {
    pub scene: Scene,
    pub diagnostics: Vec<Diagnostic>,
    pub text: Vec<TextItem>,
    pub fills: Vec<OutlineFill>,
    pub pictures: Vec<PicturePlacement>,
    pub viewports: Vec<ViewportShowing>,
    pub(super) sources: Vec<(u32, Provenance)>,
    pub(super) glyph_clips: Vec<Arc<[ClipBoundary]>>,
}

impl CompiledSheet {
    pub(super) fn new(scene: Scene) -> Self {
        Self {
            scene,
            diagnostics: Vec::new(),
            text: Vec::new(),
            fills: Vec::new(),
            pictures: Vec::new(),
            viewports: Vec::new(),
            sources: Vec::new(),
            glyph_clips: Vec::new(),
        }
    }

    /// Provenance shared by the items with this draw rank.
    pub fn source(&self, order: u32) -> Option<&Provenance> {
        let index = self.sources.binary_search_by_key(&order, |(rank, _)| *rank).ok()?;
        Some(&self.sources[index].1)
    }

    /// Clip predicates of a run in `scene.glyphs`, outermost first.
    pub fn glyph_clips(&self, glyph_index: usize) -> Option<&[ClipBoundary]> {
        if glyph_index >= self.scene.glyphs.len() {
            return None;
        }
        Some(self.glyph_clips.get(glyph_index).map_or(&[], |clips| clips.as_ref()))
    }
}
