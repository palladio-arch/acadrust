//! Borrowed text inputs used during a streaming compilation.

use std::sync::Arc;

use crate::entities::{AttachmentPoint, DrawingDirection, LineSpacingStyle, MTextColumnData, TextHorizontalAlignment, TextVerticalAlignment};
use crate::types::Vector3;

use super::{ClipBoundary, CompileLimit, ParagraphText, RecordId, SingleLineText, Style, TextBackground, TextContent, TextFont, TextItem, TextTransform};

/// Either the compiler's limit or a refusal from the text visitor.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CompileTextError<E> {
    Limit(CompileLimit),
    Visitor(E),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TextContentRef<'a> {
    SingleLine(SingleLineTextRef<'a>),
    Paragraph(ParagraphTextRef<'a>),
}

impl TextContentRef<'_> {
    /// How far the text can reach along its two axes from its origin, in its
    /// own units and before any layout: never less than it does.
    pub(super) fn reach(&self, vertical: bool) -> [f64; 2] {
        match self {
            Self::SingleLine(text) => {
                let [x, y] = line_reach(text.value, text.height, text.width_factor, text.oblique, vertical);
                // A text with a justification hangs on its second point.
                let aligned = text.horizontal != TextHorizontalAlignment::Left
                    || text.vertical != TextVerticalAlignment::Baseline;
                let hang = if aligned { text.alignment_point } else { Vector3::ZERO };
                [x + hang.x.abs(), y + hang.y.abs()]
            }
            Self::Paragraph(text) => {
                let measured = [text.measured_width, text.measured_height];
                if measured.iter().all(|size| *size > 0.0) && text.columns.is_none() {
                    return [measured[0].max(text.rectangle_width), measured[1]];
                }
                // An inline height or width can be anything.
                if text.columns.is_some() || text.value.contains("\\H") || text.value.contains("\\W") {
                    return [f64::INFINITY; 2];
                }
                let [x, _] = line_reach(text.value, text.height, 1.0, 0.0, false);
                [x.max(text.rectangle_width), x * text.line_spacing_factor.abs().max(1.0)]
            }
        }
    }
}

/// No letter is wider than two heights, or hangs deeper than one.
pub(super) fn line_reach(text: &str, height: f64, width_factor: f64, oblique: f64, vertical: bool) -> [f64; 2] {
    let height = height.abs();
    let run = text.chars().count() as f64 * 2.0 * height;
    let y = if vertical { run.max(2.0 * height) } else { 2.0 * height };
    [run * width_factor.abs().max(1.0) + y * oblique.tan().abs(), y]
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SingleLineTextRef<'a> {
    pub value: &'a str,
    pub height: f64,
    pub width_factor: f64,
    pub oblique: f64,
    pub horizontal: TextHorizontalAlignment,
    pub vertical: TextVerticalAlignment,
    pub alignment_point: Vector3,
    pub backward: bool,
    pub upside_down: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParagraphTextRef<'a> {
    pub value: &'a str,
    pub height: f64,
    pub rectangle_width: f64,
    pub measured_width: f64,
    pub measured_height: f64,
    pub attachment: AttachmentPoint,
    pub direction: DrawingDirection,
    pub line_spacing_style: LineSpacingStyle,
    pub line_spacing_factor: f64,
    pub columns: Option<&'a MTextColumnData>,
    pub background: Option<TextBackground>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextFontRef<'a> {
    pub style_name: &'a str,
    pub primary: &'a str,
    pub companion: Option<&'a str>,
    pub fixed_height: f64,
    pub width_factor: f64,
    pub oblique: f64,
    pub vertical: bool,
    pub backward: bool,
    pub upside_down: bool,
}

/// One deferred showing, valid during the visitor call. Stored text and font
/// names are borrowed from the drawing rather than copied for each viewport.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextItemRef<'a> {
    pub order: u32,
    pub record: Option<RecordId>,
    pub content: TextContentRef<'a>,
    pub transform: TextTransform,
    pub font: TextFontRef<'a>,
    pub style: &'a Arc<Style>,
    pub clips: &'a Arc<[ClipBoundary]>,
}

impl TextItemRef<'_> {
    /// Retain this showing beyond the visitor call.
    pub fn to_owned(self) -> TextItem {
        let content = match self.content {
            TextContentRef::SingleLine(text) => TextContent::SingleLine(SingleLineText {
                value: text.value.to_owned(),
                height: text.height,
                width_factor: text.width_factor,
                oblique: text.oblique,
                horizontal: text.horizontal,
                vertical: text.vertical,
                alignment_point: text.alignment_point,
                backward: text.backward,
                upside_down: text.upside_down,
            }),
            TextContentRef::Paragraph(text) => TextContent::Paragraph(ParagraphText {
                value: text.value.to_owned(),
                height: text.height,
                rectangle_width: text.rectangle_width,
                measured_width: text.measured_width,
                measured_height: text.measured_height,
                attachment: text.attachment,
                direction: text.direction,
                line_spacing_style: text.line_spacing_style,
                line_spacing_factor: text.line_spacing_factor,
                columns: text.columns.cloned(),
                background: text.background,
            }),
        };
        let font = self.font;
        TextItem {
            order: self.order,
            record: self.record,
            content,
            transform: self.transform,
            font: TextFont {
                style_name: font.style_name.to_owned(),
                primary: font.primary.to_owned(),
                companion: font.companion.map(str::to_owned),
                fixed_height: font.fixed_height,
                width_factor: font.width_factor,
                oblique: font.oblique,
                vertical: font.vertical,
                backward: font.backward,
                upside_down: font.upside_down,
            },
            style: Arc::clone(self.style),
            clips: Arc::clone(self.clips),
        }
    }
}
