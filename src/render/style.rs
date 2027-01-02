//! ByLayer, ByBlock, and layer-0 resolution.

use std::collections::HashMap;
use std::sync::Arc;

use crate::document::CadDocument;
use crate::entities::EntityCommon;
use crate::tables::LineType;
use crate::types::{Color, LineWeight, Transparency};

use super::attachment::{LinetypeScope, Look};
use super::scene::Style;
use super::visual_style::ResolvedVisualStyle;

const DEFAULT_LINEWEIGHT_MM: f64 = 0.25;

#[derive(Clone)]
pub(crate) struct Frame {
    /// `true` while walking the contents of an insert.
    pub in_insert: bool,
    pub layer: String,
    layer_scope: usize,
    pub color: Color,
    pub lineweight: LineWeight,
    pub linetype: String,
    linetype_scope: LinetypeScope,
    pub transparency: Transparency,
}

impl Frame {
    pub(crate) fn model() -> Self {
        Self {
            in_insert: false,
            layer: "0".to_string(),
            layer_scope: 0,
            color: Color::ByLayer,
            lineweight: LineWeight::ByLayer,
            linetype: "ByLayer".to_string(),
            linetype_scope: LinetypeScope::Host,
            transparency: Transparency::ByLayer,
        }
    }

    /// The paint a nested ByBlock or layer-0 entity inherits from this insert.
    ///
    /// What is `ByLayer` on the insert is looked up here, on the insert's own
    /// effective layer: a ByBlock child may be on another layer, and a ByBlock
    /// insert inside this one on a third.
    pub(crate) fn from_insert(
        look: Look<'_>,
        parent: &Self,
        common: &EntityCommon,
    ) -> Self {
        let (layer_scope, layer) = parent.layer_of(look.scope(), &common.layer);
        let row = look.layer(layer_scope, layer);
        let color = match inherit_color(common.color, parent) {
            Color::ByLayer => row.map_or(Color::WHITE, |row| row.color),
            color => color,
        };
        let lineweight = match inherit_weight(common.line_weight, parent) {
            LineWeight::ByLayer => row.map_or(LineWeight::Default, |row| row.line_weight),
            weight => weight,
        };
        let transparency = match inherit_transparency(common.transparency, parent) {
            Transparency::ByLayer => row.map_or(Transparency::OPAQUE, |row| row.transparency),
            transparency => transparency,
        };
        let (linetype_scope, linetype) = match inherit_linetype(&common.linetype, look.linetype_scope(look.scope()), parent) {
            (_, "ByLayer") => look.layer_linetype(layer_scope, layer),
            other => other,
        };
        Self {
            in_insert: true,
            layer: layer.to_owned(),
            layer_scope,
            color,
            lineweight,
            linetype: linetype.to_owned(),
            linetype_scope,
            transparency,
        }
    }

    pub(crate) fn layer_of<'a>(&'a self, scope: usize, name: &'a str) -> (usize, &'a str) {
        if self.in_insert && name.eq_ignore_ascii_case("0") {
            (self.layer_scope, &self.layer)
        } else if name.is_empty() {
            (scope, "0")
        } else {
            (scope, name)
        }
    }
}

pub(crate) fn resolve_style(
    look: Look<'_>,
    common: &EntityCommon,
    frame: &Frame,
    visual: &ResolvedVisualStyle,
    sheet: bool,
    plot_weight_scale: Option<f64>,
) -> Style {
    let (scope, layer_name) = frame.layer_of(look.scope(), &common.layer);
    let layer = look.layer(scope, layer_name);
    let color = inherit_color(common.color, frame);
    let color = if matches!(color, Color::ByLayer) {
        layer.map(|layer| layer.color).unwrap_or(Color::WHITE)
    } else {
        color
    };
    let (aci, rgb) = match color {
        Color::Index(7) => (Some(7), [255, 255, 255]),
        Color::Rgb { r, g, b } => (None, [r, g, b]),
        Color::Index(index) => {
            let (r, g, b) = crate::types::aci_table::aci_to_rgb(index).unwrap_or((255, 255, 255));
            (Some(index), [r, g, b])
        }
        Color::None => (None, [0, 0, 0]),
        Color::ByBlock | Color::ByLayer => (Some(7), [255, 255, 255]),
    };
    let transparency = inherit_transparency(common.transparency, frame);
    let transparency = if transparency.is_by_layer() {
        layer
            .map(|layer| layer.transparency)
            .unwrap_or(Transparency::OPAQUE)
    } else {
        transparency
    };
    let opacity = 1.0 - transparency.alpha() as f32 / 255.0;

    let weight = inherit_weight(common.line_weight, frame);
    let weight = if matches!(weight, LineWeight::ByLayer) {
        layer
            .map(|layer| layer.line_weight)
            .unwrap_or(LineWeight::Default)
    } else {
        weight
    };
    let cosmetic = plot_weight_scale.map_or(!visual.lineweights || !look.header().lineweight_display, |scale| scale == 0.0);
    let lineweight_mm = if cosmetic {
        0.0
    } else {
        let millimetres = match weight {
            LineWeight::Value(value) => f64::from(value) / 100.0,
            LineWeight::Default | LineWeight::ByLayer | LineWeight::ByBlock => {
                DEFAULT_LINEWEIGHT_MM
            }
        };
        millimetres * plot_weight_scale.unwrap_or(1.0)
    };

    Style {
        layer: layer.map_or(layer_name, |row| row.name.as_str()).to_owned(),
        aci7: aci == Some(7),
        aci,
        rgb,
        opacity,
        lineweight_mm,
        cosmetic,
        sheet: sheet && !cosmetic,
    }
}

/// Distinct resolved styles, each allocated once and shared by every
/// primitive that looks the same (see [`Style`]).
#[derive(Default)]
pub(crate) struct StyleCache(HashMap<StyleKey, Arc<Style>>);

/// [`Style`] with its floats compared bit for bit, so it can key a map.
#[derive(PartialEq, Eq, Hash)]
struct StyleKey {
    layer: String,
    aci7: bool,
    aci: Option<u8>,
    rgb: [u8; 3],
    opacity: u32,
    lineweight_mm: u64,
    cosmetic: bool,
    sheet: bool,
}

impl StyleCache {
    /// The shared copy of `style`.
    pub(crate) fn share(&mut self, style: Style) -> Arc<Style> {
        let key = StyleKey {
            layer: style.layer,
            aci7: style.aci7,
            aci: style.aci,
            rgb: style.rgb,
            opacity: style.opacity.to_bits(),
            lineweight_mm: style.lineweight_mm.to_bits(),
            cosmetic: style.cosmetic,
            sheet: style.sheet,
        };
        if let Some(shared) = self.0.get(&key) {
            return Arc::clone(shared);
        }
        let shared = Arc::new(Style {
            layer: key.layer.clone(),
            aci7: key.aci7,
            aci: key.aci,
            rgb: key.rgb,
            opacity: f32::from_bits(key.opacity),
            lineweight_mm: f64::from_bits(key.lineweight_mm),
            cosmetic: key.cosmetic,
            sheet: key.sheet,
        });
        self.0.insert(key, Arc::clone(&shared));
        shared
    }

    /// The shared copy of `style` changed by `edit`.
    pub(crate) fn edit(&mut self, style: &Style, edit: impl FnOnce(&mut Style)) -> Arc<Style> {
        let mut style = style.clone();
        edit(&mut style);
        self.share(style)
    }
}

/// One fitted linetype element. Length is already multiplied by `LTSCALE`,
/// the entity scale and the scale of the inserts around the entity. Positive
/// is a dash, negative a gap, zero a dot. `scale` (the height of a text or
/// shape mark) leaves the insert scale out: the mark is drawn through the
/// insert transform, which applies it.
#[derive(Debug, Clone)]
pub(crate) struct PatternMark {
    pub length: f64,
    pub text: Option<String>,
    pub shape_number: Option<u16>,
    pub style_name: std::borrow::Cow<'static, str>,
    pub(super) style_scope: LinetypeScope,
    pub scale: f64,
    pub rotation: f64,
    pub absolute: bool,
    pub upright: bool,
    pub offset_along: f64,
    pub offset_perp: f64,
}

/// The named pattern after resolving ByLayer and ByBlock.
pub(super) fn patterned_linetype<'a>(
    look: Look<'a>,
    common: &EntityCommon,
    frame: &Frame,
) -> Option<(LinetypeScope, &'a LineType)> {
    broken_linetype(look, common, frame).filter(|(_, lt)| lt.pattern_length != 0.0)
}

/// As [`patterned_linetype`], with a linetype that lists dashes but has no
/// length, which is drawn unbroken.
pub(super) fn broken_linetype<'a>(
    look: Look<'a>,
    common: &EntityCommon,
    frame: &Frame,
) -> Option<(LinetypeScope, &'a LineType)> {
    let (scope, name) = inherit_linetype(&common.linetype, look.linetype_scope(look.scope()), frame);
    let (scope, name) = if name.eq_ignore_ascii_case("bylayer") {
        let (layer_scope, layer_name) = frame.layer_of(look.scope(), &common.layer);
        look.layer_linetype(layer_scope, layer_name)
    } else {
        (scope, name)
    };
    look.line_type(scope, name).filter(|(_, lt)| {
        !lt.is_continuous() && !is_inherited_name(&lt.name)
    })
}

pub(crate) fn pattern_elements(
    look: Look<'_>,
    common: &EntityCommon,
    frame: &Frame,
    visual: &ResolvedVisualStyle,
    pattern_scale: f64,
    block_scale: f64,
) -> Vec<PatternMark> {
    if !visual.linetypes {
        return Vec::new();
    }
    let Some((scope, linetype)) = patterned_linetype(look, common, frame) else {
        return Vec::new();
    };
    let scale = look.header().linetype_scale * common.linetype_scale * pattern_scale.abs();
    // Lengths along and across the curve, which is already in world units:
    // a block's linetype is generated in block space.
    let reach = scale * block_scale.abs();
    linetype
        .elements
        .iter()
        .map(|element| {
            let mut mark = PatternMark {
                length: element.length * reach,
                text: None,
                shape_number: None,
                style_name: std::borrow::Cow::Borrowed("Standard"),
                style_scope: scope,
                scale,
                rotation: 0.0,
                absolute: false,
                upright: false,
                offset_along: 0.0,
                offset_perp: 0.0,
            };
            if let Some(complex) = element.complex.as_ref().filter(|complex| mark_draws(complex)) {
                mark.style_name = look.linetype_doc(scope)
                    .text_styles
                    .iter()
                    .find(|style| style.handle == complex.style_handle)
                    .map(|style| std::borrow::Cow::Owned(style_key(style)))
                    .unwrap_or_else(|| match complex.content {
                        // A shape cannot be stood in for: name the style that
                        // is missing, so that it is reported.
                        crate::tables::LineTypeComplexContent::Shape { .. } => {
                            std::borrow::Cow::Owned(format!(
                                "\u{0}{:X}",
                                complex.style_handle.value()
                            ))
                        }
                        _ => std::borrow::Cow::Borrowed("Standard"),
                    });
                mark.scale = complex.scale * scale;
                mark.rotation = complex.rotation;
                mark.absolute = complex.absolute_rotation;
                mark.upright = complex.upright;
                mark.offset_along = complex.offset[0] * reach;
                mark.offset_perp = complex.offset[1] * reach;
                match &complex.content {
                    crate::tables::LineTypeComplexContent::Text { text } => {
                        mark.text = Some(text.clone());
                    }
                    crate::tables::LineTypeComplexContent::Shape { shape_number } => {
                        mark.shape_number = Some(*shape_number as u16);
                    }
                }
            }
            mark
        })
        .collect()
}

/// What a mark calls its style. Shape-file styles have no name, so one is
/// called by its handle instead.
fn style_key(style: &crate::tables::TextStyle) -> String {
    if style.name.is_empty() {
        format!("\u{0}{:X}", style.handle.value())
    } else {
        style.name.clone()
    }
}

/// The text style called `name`: a style's name, or its [`style_key`].
pub(crate) fn text_style<'a>(
    doc: &'a CadDocument,
    name: &str,
) -> Option<&'a crate::tables::TextStyle> {
    match name.strip_prefix('\u{0}') {
        Some(handle) => {
            let handle = u64::from_str_radix(handle, 16).ok()?;
            doc.text_styles.iter().find(|style| style.handle.value() == handle)
        }
        None => doc.text_styles.get(name),
    }
}

/// Whether a complex linetype element has anything to draw. Shape 0 is the
/// header record of a shape file, never a glyph, and an empty text draws
/// nothing: such an element is a plain dash, gap or dot. Some files store
/// every plain element of a simple linetype with the shape flag set, shape
/// 0, no style and scale 0 (the reader keeps the flag, so the linetype
/// writes back as it was read).
fn mark_draws(complex: &crate::tables::LineTypeComplexData) -> bool {
    match &complex.content {
        crate::tables::LineTypeComplexContent::Shape { shape_number } => *shape_number != 0,
        crate::tables::LineTypeComplexContent::Text { text } => !text.is_empty(),
    }
}

fn inherit_color(color: Color, frame: &Frame) -> Color {
    if color == Color::ByBlock {
        if frame.in_insert {
            frame.color
        } else {
            Color::WHITE
        }
    } else {
        color
    }
}

fn inherit_weight(weight: LineWeight, frame: &Frame) -> LineWeight {
    if weight == LineWeight::ByBlock {
        if frame.in_insert {
            frame.lineweight
        } else {
            LineWeight::Default
        }
    } else {
        weight
    }
}

fn inherit_transparency(transparency: Transparency, frame: &Frame) -> Transparency {
    if transparency.is_by_block() {
        if frame.in_insert {
            frame.transparency
        } else {
            Transparency::ByLayer
        }
    } else {
        transparency
    }
}

fn inherit_linetype<'a>(name: &'a str, scope: LinetypeScope, frame: &'a Frame) -> (LinetypeScope, &'a str) {
    if name.is_empty() || name.eq_ignore_ascii_case("bylayer") {
        (scope, "ByLayer")
    } else if name.eq_ignore_ascii_case("byblock") {
        if frame.in_insert {
            (frame.linetype_scope, frame.linetype.as_str())
        } else {
            (scope, "Continuous")
        }
    } else {
        (scope, name)
    }
}

fn is_inherited_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("bylayer") || name.eq_ignore_ascii_case("byblock")
}
