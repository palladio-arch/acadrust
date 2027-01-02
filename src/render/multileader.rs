//! What a MULTILEADER is drawn from.

use crate::document::CadDocument;
use crate::entities::modification::explode::{has_landing, leader_common};
use crate::entities::{
    EntityType, LeaderRoot, Line, LwPolyline, MText, MultiLeader, MultiLeaderPathType, TextAttachmentType as At,
};
use crate::types::{Handle, Matrix3, Vector2, Vector3};

/// The box of a line of an MTEXT, as AutoCAD counts it, along the text's line
/// direction and its up direction, both from the origin of the drawing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextLineExtent {
    /// The base line.
    pub up: f64,
    /// Where the line begins.
    pub start: f64,
    /// The end of the ink of its last sign.
    pub end: f64,
    /// The lowest ink.
    pub bottom: f64,
    /// The letter height above the base line, or the highest ink above that.
    pub top: f64,
}

/// The parts the compiler draws a MULTILEADER from, in their order: for each
/// leader line its arrowhead, a SOLID or the INSERT of its block, and its
/// segments, LINEs or a SPLINE; the landing, a LINE; the text, an MTEXT with
/// its style, colour and mask; the block content, an INSERT with its
/// attributes; the lines that go on under the text; and the frame of the
/// text, an LWPOLYLINE.
///
/// Each part carries the layer, colour, lineweight and linetype it is drawn
/// with, where ByLayer and ByBlock are those of `leader`, and a null handle.
/// An annotative multileader is taken as stored, not at the scale of a
/// viewport.
///
/// `measure` gives the boxes of the lines of the text, which it gets in its
/// style. It is asked only for a frame or a line under the text; without a
/// box from it there is neither.
pub fn multileader_parts(
    doc: &CadDocument,
    leader: &MultiLeader,
    measure: &mut dyn FnMut(&MText) -> Vec<TextLineExtent>,
) -> Vec<EntityType> {
    let mut parts = doc.flatten_multileader_with_context(leader);
    let context = &leader.context;
    let Some(mtext) = parts.iter_mut().find_map(|part| match part {
        EntityType::MText(mtext) => Some(mtext),
        _ => None,
    }) else {
        return parts;
    };
    let style = context.text_style_handle.or(leader.text_style_handle).filter(|handle| !handle.is_null())
        .and_then(|handle| doc.text_styles.iter().find(|style| style.handle == handle));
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

    let (u, v) = super::compile::mtext_text_axes(mtext);
    let landings: Vec<_> = if has_landing(leader) && leader.path_type != MultiLeaderPathType::Invisible {
        context.leader_roots.iter().filter_map(|root| landing_at(leader, root, u)).collect()
    } else {
        Vec::new()
    };
    let goes_on = landings.iter().any(|landing| leader.extend_leader_to_text || landing.underlines());
    if !goes_on && !leader.text_frame {
        return parts;
    }
    let lines = measure(mtext);
    if lines.is_empty() {
        return parts;
    }
    // Attachment 8 underlines every line of the text as well.
    if landings.iter().any(|landing| landing.attached == At::BottomOfTopLineUnderlineAll) {
        mtext.value.insert_str(0, "\\L");
    }
    let slack = 0.5 * mtext.height.abs();
    let frame = leader.text_frame.then(|| text_frame(leader, mtext, [u, v], &lines));
    let under: Vec<_> = landings.iter().filter_map(|landing| landing.under_text(leader, &lines, u, slack)).collect();
    parts.extend(under);
    parts.extend(frame);
    doc.name_linetypes(&mut parts, Some(&leader.common));
    parts
}

/// A landing that comes to the text from its left or its right.
struct Landing<'a> {
    root: &'a LeaderRoot,
    direction: Vector3,
    /// Along the lines of the text; negative from its right.
    along: f64,
    attached: At,
}

fn landing_at<'a>(leader: &MultiLeader, root: &'a LeaderRoot, u: Vector3) -> Option<Landing<'a>> {
    let length = root.direction.length();
    if length <= f64::EPSILON || root.landing_distance <= 0.0 {
        return None;
    }
    let direction = root.direction * (1.0 / length);
    let along = direction.dot(&u);
    let context = &leader.context;
    let attached = if along < 0.0 { context.text_right_attachment } else { context.text_left_attachment };
    (along.abs() >= 0.5).then_some(Landing { root, direction, along, attached })
}

impl Landing<'_> {
    /// Whether the line of the leader goes on under the text. AutoCAD does so
    /// for the attachments 6 and 8, and not for 7.
    fn underlines(&self) -> bool {
        matches!(self.attached, At::BottomOfTopLineUnderlineBottomLine | At::BottomOfTopLineUnderlineAll)
    }

    /// The line from the end of the landing under the text: to the far end of
    /// its longest line; or, for "extend leader to text", to the near end of
    /// the line it is attached to, a landing gap short of it, where that line
    /// stops short of the text's box.
    fn under_text(&self, leader: &MultiLeader, lines: &[TextLineExtent], u: Vector3, slack: f64) -> Option<EntityType> {
        let far = |lines: &mut dyn Iterator<Item = &TextLineExtent>, end: bool| {
            if end { lines.map(|line| line.end).fold(f64::NEG_INFINITY, f64::max) } else { lines.map(|line| line.start).fold(f64::INFINITY, f64::min) }
        };
        let edge = if self.underlines() {
            far(&mut lines.iter(), self.along > 0.0)
        } else if leader.extend_leader_to_text {
            let heights = lines.iter().map(|line| line.up);
            let height = match self.attached {
                At::TopOfTopLine | At::MiddleOfTopLine | At::BottomOfTopLineUnderlineTopLine => heights.fold(f64::NEG_INFINITY, f64::max),
                At::MiddleOfBottomLine | At::BottomOfBottomLine | At::BottomLine => heights.fold(f64::INFINITY, f64::min),
                _ => return None,
            };
            far(&mut lines.iter().filter(|line| (line.up - height).abs() < slack), self.along < 0.0)
                - leader.context.landing_gap * self.along.signum()
        } else {
            return None;
        };
        let root = self.root;
        let reach = (edge - root.connection_point.dot(&u)) / self.along;
        if !reach.is_finite() || reach <= root.landing_distance * (1.0 + 1e-9) {
            return None;
        }
        let mut rule = Line::from_points(
            root.connection_point + self.direction * root.landing_distance,
            root.connection_point + self.direction * reach,
        );
        rule.common = leader_common(leader, None);
        rule.common.handle = Handle::NULL;
        Some(EntityType::Line(rule))
    }
}

/// The frame of the text: its box and a landing gap on each side, with the
/// look of the leader.
fn text_frame(leader: &MultiLeader, mtext: &MText, [u, v]: [Vector3; 2], lines: &[TextLineExtent]) -> EntityType {
    let gap = leader.context.landing_gap;
    let lowest = |of: fn(&TextLineExtent) -> f64| lines.iter().map(of).fold(f64::INFINITY, f64::min) - gap;
    let highest = |of: fn(&TextLineExtent) -> f64| lines.iter().map(of).fold(f64::NEG_INFINITY, f64::max) + gap;
    let (left, right) = (lowest(|line| line.start), highest(|line| line.end));
    let (bottom, top) = (lowest(|line| line.bottom), highest(|line| line.top));
    let normal = u.cross(&v);
    let depth = normal * mtext.insertion_point.dot(&normal);
    let to_object = Matrix3::arbitrary_axis(normal).transpose();
    let mut frame = LwPolyline::new();
    frame.common = leader_common(leader, None);
    frame.common.handle = Handle::NULL;
    frame.normal = normal;
    for (x, y) in [(left, bottom), (right, bottom), (right, top), (left, top)] {
        let corner = to_object * (depth + u * x + v * y);
        frame.elevation = corner.z;
        frame.add_point(Vector2::new(corner.x, corner.y));
    }
    frame.close();
    EntityType::LwPolyline(frame)
}
