//! What AutoCAD shows of a SOLID or TRACE, also where corners coincide.

use crate::entities::Solid;
use crate::types::{Matrix3, Vector3};

/// The parts of a filled SOLID: see [`solid_parts`].
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct SolidParts {
    /// The filled area, counterclockwise as seen along the normal and without
    /// overlaps.
    pub triangles: Vec<[Vector3; 3]>,
    /// Where the outline runs back on itself and encloses nothing AutoCAD
    /// plots a line of no width.
    pub lines: Vec<[Vector3; 2]>,
}

/// What of `solid` is filled, in the coordinates of its drawing.
///
/// It is what the outline through the first, second, fourth and third corner
/// encloses; two triangles where that crosses itself. Where it encloses
/// nothing, as with the fourth corner on the first, the triangle of the first
/// three corners is filled.
pub fn solid_parts(solid: &Solid) -> SolidParts {
    let corners = [solid.first_corner, solid.second_corner, solid.third_corner, solid.fourth_corner];
    let reach = corners.iter().map(|corner| (*corner - corners[0]).length_squared()).fold(0.0, f64::max);
    // Twice the area, and none where only the last digits make one.
    let area = |[a, b, c]: [Vector3; 3]| {
        let area = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
        if area.abs() <= 1e-12 * reach { 0.0 } else { area }
    };
    let [first, second, third, fourth] = corners;
    let outline = [first, second, fourth, third];
    let crossing = |[a, b, c, d]: [Vector3; 4]| {
        let (from, to) = (area([a, b, c]), area([a, b, d]));
        (from * to < 0.0 && area([c, d, a]) * area([c, d, b]) < 0.0).then(|| c + (d - c) * (from / (from - to)))
    };
    let [a, b, c, d] = outline;
    let pair = if let Some(middle) = crossing([a, b, c, d]) {
        Some([[middle, b, c], [middle, d, a]])
    } else if let Some(middle) = crossing([b, c, d, a]) {
        Some([[middle, c, d], [middle, a, b]])
    } else {
        // Split from the corner that turns inwards, where there is one.
        [[[a, b, c], [a, c, d]], [[b, c, d], [b, d, a]]].into_iter().find(|[one, other]| {
            let (one, other) = (area(*one), area(*other));
            one * other >= 0.0 && one + other != 0.0
        })
    };
    let pair = pair.unwrap_or([[first, second, third], [first; 3]]);
    let triangles: Vec<_> = pair.into_iter().filter(|triangle| area(*triangle) != 0.0)
        .map(|[a, b, c]| if area([a, b, c]) > 0.0 { [a, b, c] } else { [a, c, b] }).collect();

    let sides: Vec<_> = outline.into_iter().zip(outline.into_iter().cycle().skip(1)).filter(|(from, to)| from != to).collect();
    let mut lines: Vec<[Vector3; 2]> = Vec::new();
    for (&(from, turn), &(_, to)) in sides.iter().zip(sides.iter().cycle().skip(1)) {
        let (there, back) = (turn - from, to - turn);
        if area([from, turn, to]) != 0.0 || there.x * back.x + there.y * back.y >= 0.0 {
            continue;
        }
        let line = if there.length_squared() >= back.length_squared() { [from, turn] } else { [turn, to] };
        let known = |ends: &[Vector3]| line.iter().all(|end| ends.contains(end));
        if !lines.iter().any(|line| known(line)) && !triangles.iter().any(|triangle| known(triangle)) {
            lines.push(line);
        }
    }

    let basis = Matrix3::arbitrary_axis(solid.normal);
    SolidParts {
        triangles: triangles.into_iter().map(|triangle| triangle.map(|corner| basis * corner)).collect(),
        lines: lines.into_iter().map(|line| line.map(|end| basis * end)).collect(),
    }
}
