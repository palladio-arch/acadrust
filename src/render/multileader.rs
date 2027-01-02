//! What a MULTILEADER is drawn from.

use crate::document::CadDocument;
use crate::entities::modification::explode::leader_common;
use crate::entities::{
    EntityType, Line, MText, MultiLeader, MultiLeaderPathType, TextAttachmentType as At,
};
use crate::types::Handle;

/// Where a line of an MTEXT runs in the drawing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextLineExtent {
    /// Its base line along the text's up direction.
    pub up: f64,
    /// Its first sign along the text's line direction.
    pub start: f64,
    /// The end of its last sign that is no space, along the same direction.
    pub end: f64,
}

/// The parts the compiler draws a MULTILEADER from, in their order: for each
/// leader line its arrowhead, a SOLID or the INSERT of its block, and its
/// segments, LINEs or a SPLINE; the landing, a LINE; the text, an MTEXT with
/// its style, colour and mask; the block content, an INSERT with its
/// attributes; and the line that goes on under the text where the leader is
/// extended to it.
///
/// Each part carries the layer, colour, lineweight and linetype it is drawn
/// with, where ByLayer and ByBlock are those of `leader`, and a null handle.
/// An annotative multileader is taken as stored, not at the scale of a
/// viewport.
///
/// `measure` gives the lines of the text, for the one that goes on under it.
/// It is asked only for that, and with the text still in the style
/// "Standard". Without a line from it there is none under the text.
pub fn multileader_parts(
    doc: &CadDocument,
    leader: &MultiLeader,
    measure: &mut dyn FnMut(&MText) -> Vec<TextLineExtent>,
) -> Vec<EntityType> {
    let mut parts = doc.flatten_multileader_with_context(leader);
    if leader.extend_leader_to_text && leader.enable_dogleg && leader.path_type != MultiLeaderPathType::Invisible {
        let text = parts.iter().find_map(|part| match part {
            EntityType::MText(mtext) => Some(mtext),
            _ => None,
        });
        if let Some(text) = text {
            let extensions = leader_extensions(leader, text, measure);
            parts.extend(extensions);
        }
    }
    let context = &leader.context;
    let style = context.text_style_handle.or(leader.text_style_handle).filter(|handle| !handle.is_null())
        .and_then(|handle| doc.text_styles.iter().find(|style| style.handle == handle));
    for part in &mut parts {
        let EntityType::MText(mtext) = part else { continue };
        if let Some(style) = style {
            mtext.style.clone_from(&style.name);
        }
        // The mask is kept on the multileader, not on the text it shows: 291
        // asks for the window colour, 292 says there is a fill.
        if context.background_fill_enabled || context.background_mask_fill_on {
            mtext.background_fill_flags = if context.background_fill_enabled { 3 } else { 1 };
            mtext.background_scale = context.background_scale_factor;
            mtext.background_color = context.background_fill_color;
        }
    }
    parts
}

/// "Extend leader to text": the landing runs on past its own length to the
/// end of the line of text it is attached to, a landing gap short of it,
/// where that line stops short of the text's box.
fn leader_extensions(
    leader: &MultiLeader,
    mtext: &MText,
    measure: &mut dyn FnMut(&MText) -> Vec<TextLineExtent>,
) -> Vec<EntityType> {
    let lines = measure(mtext);
    let (u, _) = super::compile::mtext_text_axes(mtext);
    let top = lines.iter().map(|line| line.up).fold(f64::NEG_INFINITY, f64::max);
    let bottom = lines.iter().map(|line| line.up).fold(f64::INFINITY, f64::min);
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
        let height = match attached {
            At::TopOfTopLine
            | At::MiddleOfTopLine
            | At::BottomOfTopLineUnderlineBottomLine
            | At::BottomOfTopLineUnderlineTopLine
            | At::BottomOfTopLineUnderlineAll => top,
            At::MiddleOfBottomLine | At::BottomOfBottomLine | At::BottomLine => bottom,
            At::MiddleOfText | At::CenterOfText | At::CenterOfTextOverline => continue,
        };
        let on_line = lines.iter().filter(|line| (line.up - height).abs() < slack);
        let edge = if along < 0.0 {
            on_line.map(|line| line.end).fold(f64::NEG_INFINITY, f64::max) + context.landing_gap
        } else {
            on_line.map(|line| line.start).fold(f64::INFINITY, f64::min) - context.landing_gap
        };
        let reach = (edge - root.connection_point.dot(&u)) / along;
        if reach.is_finite() && reach > root.landing_distance {
            let mut rule = Line::from_points(
                root.connection_point + direction * root.landing_distance,
                root.connection_point + direction * reach,
            );
            rule.common = leader_common(leader, None);
            rule.common.handle = Handle::NULL;
            extensions.push(EntityType::Line(rule));
        }
    }
    extensions
}
