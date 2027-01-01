//! Text payloads before font choice, shaping, or paragraph layout.

use crate::entities::{MText, TextHorizontalAlignment as H, TextVerticalAlignment as V};
use crate::tables::TextStyle;
use crate::types::{Matrix3, Transform, Vector3};

use super::text_draw::GlyphLabel;
use super::{ParagraphTextRef, SingleLineTextRef, TextBackground, TextFontRef, TextTransform};

pub(super) fn requested_font<'a>(name: &'a str, style: Option<&'a TextStyle>) -> TextFontRef<'a> {
    let primary = style.map(|style| {
        if style.font_file.is_empty() { &style.true_type_font } else { &style.font_file }
    });
    TextFontRef {
        style_name: name,
        primary: primary.map_or("", String::as_str),
        companion: style.filter(|style| !style.big_font_file.is_empty()).map(|style| style.big_font_file.as_str()),
        fixed_height: style.map_or(0.0, |style| style.height),
        width_factor: style.map_or(1.0, |style| style.width_factor),
        oblique: style.map_or(0.0, |style| style.oblique_angle),
        vertical: style.is_some_and(|style| style.is_vertical),
        backward: style.is_some_and(|style| style.flags.backward),
        upside_down: style.is_some_and(|style| style.flags.upside_down),
    }
}

pub(super) fn single_line<'a>(
    raw: &'a str,
    label: &GlyphLabel<'_>,
    anchor: &Transform,
    glyph: &Transform,
) -> (SingleLineTextRef<'a>, TextTransform) {
    let rotation = Matrix3::rotation_z(label.rotation);
    let ocs = Matrix3::arbitrary_axis(label.normal);
    let horizontal = match label.horizontal {
        1 => H::Center,
        2 => H::Right,
        3 => H::Aligned,
        4 => H::Middle,
        5 => H::Fit,
        _ => H::Left,
    };
    let vertical = match label.vertical {
        1 => V::Bottom,
        2 => V::Middle,
        3 => V::Top,
        _ => V::Baseline,
    };
    let payload = SingleLineTextRef {
        value: raw,
        height: label.height,
        width_factor: label.width_factor,
        oblique: label.oblique,
        horizontal,
        vertical,
        alignment_point: rotation.transpose() * (label.alignment - label.insertion),
        backward: label.backward,
        upside_down: label.upside_down,
    };
    let placement = TextTransform {
        origin: anchor.apply(ocs * label.insertion),
        axis_x: glyph.apply_rotation(ocs * (rotation * Vector3::UNIT_X)),
        axis_y: glyph.apply_rotation(ocs * (rotation * Vector3::UNIT_Y)),
        axis_z: glyph.apply_rotation(ocs * Vector3::UNIT_Z),
    };
    (payload, placement)
}

pub(super) fn paragraph(mtext: &MText, background: Option<TextBackground>) -> ParagraphTextRef<'_> {
    ParagraphTextRef {
        value: &mtext.value,
        height: mtext.height,
        rectangle_width: mtext.rectangle_width,
        measured_width: mtext.extents_width,
        measured_height: mtext.extents_height,
        attachment: mtext.attachment_point,
        direction: mtext.drawing_direction,
        line_spacing_style: mtext.line_spacing_style,
        line_spacing_factor: mtext.line_spacing_factor,
        columns: (mtext.column_data.column_type != 0).then_some(&mtext.column_data),
        background,
    }
}
