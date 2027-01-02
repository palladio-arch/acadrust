//! Solid and gradient hatch fills, including holes.
//!
//! `Normal` keeps what lies in an odd number of loops, also where loops
//! overlap, and so does `Outer` with its marked loops. Without marks `Outer`
//! fills only the outermost band.
//! `Ignore` fills the outer ring and drops every island.

use crate::entities::{BoundaryPathFlags, Hatch, HatchStyleType};
use crate::types::{Color, Vector2, Vector3};

use super::curves::{path_ring, to_world};

#[derive(Clone, Copy)]
struct V {
    x: f64,
    y: f64,
    z: f64,
}

impl V {
    fn from_point(point: Vector3) -> Self {
        Self {
            x: point.x,
            y: point.y,
            z: point.z,
        }
    }

    fn to_point(self) -> Vector3 {
        Vector3::new(self.x, self.y, self.z)
    }
}

/// Triangles in world coordinates, plus one RGB triple per vertex when the
/// hatch is a gradient. An empty color list means the entity style color.
pub(crate) fn solid_hatch(
    hatch: &Hatch,
    color_of: &dyn Fn(Color) -> [u8; 3],
) -> (Vec<Vector3>, Vec<[u8; 3]>) {
    // A text box path (flag 8) only keeps a label clear inside the area:
    // it never fills on its own, and it holds no boundary ring.
    let keeps_texts_clear = hatch.keeps_texts_clear();
    let (rings, text_boxes): (Vec<Vec<V>>, Vec<bool>) = hatch
        .fill_paths()
        .map(|path| (path_ring(hatch, path), keeps_texts_clear && path.flags.bits() & BoundaryPathFlags::TEXTBOX.bits() != 0))
        .filter(|(ring, _)| ring.len() >= 3)
        .map(|(ring, text_box)| (ring.into_iter().map(V::from_point).collect(), text_box))
        .unzip();
    if rings.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let style = hatch.fill_style();
    let odd = style == HatchStyleType::Normal;
    let triangles = (odd && loops_meet(&rings, &text_boxes)).then(|| odd_triangles(&rings, &text_boxes)).flatten()
        .unwrap_or_else(|| {
            let (triangles, area) = nested_triangles(style, &rings, &text_boxes);
            let filled: f64 = triangles.as_chunks::<3>().0.iter().map(|triangle| signed_area(triangle).abs()).sum();
            // A loop that crosses itself has less area than its triangles.
            if odd && (filled - area).abs() > filled.max(area) * 1e-6 {
                odd_triangles(&rings, &text_boxes).unwrap_or(triangles)
            } else {
                triangles
            }
        });
    let points: Vec<Vector3> = triangles.into_iter().map(V::to_point).collect();
    let colors = if hatch.gradient_color.is_enabled() {
        gradient_colors(hatch, &points, color_of)
    } else {
        Vec::new()
    };
    let points = points
        .into_iter()
        .map(|point| to_world(hatch, point))
        .collect();
    (points, colors)
}

/// Whether two loops cross or touch, so that their nesting alone does not say
/// what lies in which.
fn loops_meet(rings: &[Vec<V>], text_boxes: &[bool]) -> bool {
    let areas: Vec<(&Vec<V>, [f64; 4])> = rings.iter().zip(text_boxes).filter(|(_, text_box)| !**text_box)
        .map(|(ring, _)| (ring, bounds(ring))).collect();
    areas.iter().enumerate().any(|(index, (ring, around))| {
        areas[index + 1..].iter().any(|(other, beside)| rings_meet(ring, around, other, beside))
    })
}

/// The fill of what lies in an odd number of loops, however they lie.
fn odd_triangles(rings: &[Vec<V>], text_boxes: &[bool]) -> Option<Vec<V>> {
    let side = |text: bool| rings.iter().zip(text_boxes).filter(|(_, text_box)| **text_box == text)
        .map(|(ring, _)| corners(ring)).collect::<Vec<_>>();
    let shapes = super::outline::odd_areas(&side(false), &side(true)).ok()?;
    Some(shape_triangles(shapes, rings[0][0].z))
}

fn shape_triangles(shapes: Vec<Vec<Vec<[f64; 2]>>>, z: f64) -> Vec<V> {
    let mut triangles = Vec::new();
    for shape in shapes {
        let shape: Vec<Vec<V>> = shape.into_iter()
            .map(|ring| ring.into_iter().map(|[x, y]| V { x, y, z }).collect()).collect();
        if let [outer, holes @ ..] = &shape[..] {
            triangles.extend(triangulate(outer, &holes.iter().map(Vec::as_slice).collect::<Vec<_>>()));
        }
    }
    triangles
}

/// The triangles of `outer` without its `holes` and without those of the
/// `loose` text boxes that reach it, and the area they should have.
fn cut_triangles(outer: &[V], holes: &[&[V]], loose: &[&[V]]) -> (Vec<V>, f64) {
    let around = bounds(outer);
    let mut clear: Vec<_> = loose.iter().filter(|ring| reaches(&bounds(ring), &around)).map(|ring| corners(ring)).collect();
    if !clear.is_empty() {
        clear.extend(holes.iter().map(|hole| corners(hole)));
        if let Ok(shapes) = super::outline::odd_areas(&[corners(outer)], &clear) {
            let triangles = shape_triangles(shapes, outer[0].z);
            let area = triangles.as_chunks::<3>().0.iter().map(|triangle| signed_area(triangle).abs()).sum();
            return (triangles, area);
        }
    }
    let area = signed_area(outer).abs() - holes.iter().map(|hole| signed_area(hole).abs()).sum::<f64>();
    (triangulate(outer, holes), area)
}

/// Left, bottom, right and top of a ring.
fn bounds(ring: &[V]) -> [f64; 4] {
    ring.iter().fold([f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY], |[l, b, r, t], p| {
        [l.min(p.x), b.min(p.y), r.max(p.x), t.max(p.y)]
    })
}

/// Whether two such boxes share a place.
fn reaches(x: &[f64; 4], y: &[f64; 4]) -> bool {
    x[0] <= y[2] && y[0] <= x[2] && x[1] <= y[3] && y[1] <= x[3]
}

/// Whether an edge of `a` crosses or touches one of `b`. Only edges that
/// reach into the other ring's bounds are compared.
fn rings_meet(a: &[V], a_bounds: &[f64; 4], b: &[V], b_bounds: &[f64; 4]) -> bool {
    if !reaches(a_bounds, b_bounds) {
        return false;
    }
    let edges = |ring: &[V], other: &[f64; 4]| -> Vec<(V, V)> {
        (0..ring.len()).map(|i| (ring[i], ring[(i + 1) % ring.len()]))
            .filter(|(p, q)| reaches(&bounds(&[*p, *q]), other)).collect()
    };
    // In the order of their left ends, an edge meets only those that start
    // less than the widest of them before it and not after its right end.
    let mut others = edges(b, a_bounds);
    others.sort_unstable_by(|(p, q), (r, s)| p.x.min(q.x).total_cmp(&r.x.min(s.x)));
    let widest = others.iter().map(|(r, s)| (r.x - s.x).abs()).fold(0.0, f64::max);
    let side = |p: V, q: V, r: V| (q.x - p.x) * (r.y - p.y) - (q.y - p.y) * (r.x - p.x);
    for (p, q) in edges(a, b_bounds) {
        let reach = bounds(&[p, q]);
        let first = others.partition_point(|(r, s)| r.x.min(s.x) < reach[0] - widest);
        for &(r, s) in others[first..].iter().take_while(|(r, s)| r.x.min(s.x) <= reach[2]) {
            if !reaches(&reach, &bounds(&[r, s])) {
                continue;
            }
            let (along, across) = (side(p, q, r) * side(p, q, s), side(r, s, p) * side(r, s, q));
            if along <= 0.0 && across <= 0.0 {
                return true;
            }
        }
    }
    false
}

fn corners(ring: &[V]) -> Vec<[f64; 2]> {
    ring.iter().map(|point| [point.x, point.y]).collect()
}

/// The triangles, and the area of the loops less that of the holes in them
/// (for NORMAL alone).
fn nested_triangles(style: HatchStyleType, rings: &[Vec<V>], text_boxes: &[bool]) -> (Vec<V>, f64) {
    let mut parents = parents_of(rings, text_boxes);
    // A text box that crosses the ring it lies in, or overlaps another hole
    // (an island or a text box before it), is no hole the triangulator can
    // take: the fill would leak past the boundary. Such a box is loose, and
    // is cut out of the areas it reaches.
    let mut loose = Vec::new();
    for index in 0..rings.len() {
        if !text_boxes[index] {
            continue;
        }
        let keep = parents[index].is_some_and(|parent| {
            lies_within(&rings[index], &rings[parent])
                && (0..rings.len()).all(|other| {
                    other == index
                        || other == parent
                        || (text_boxes[other] && parents[other].is_none())
                        || (text_boxes[other] && other > index)
                        || !overlaps(&rings[index], &rings[other])
                })
        });
        if !keep {
            parents[index] = None;
            loose.push(rings[index].as_slice());
        }
    }
    let mut triangles = Vec::new();
    let mut area = 0.0;
    for (index, _) in rings.iter().enumerate() {
        if parents[index].is_some() || text_boxes[index] {
            continue;
        }
        match style {
            HatchStyleType::Ignore => {
                triangles.extend(triangulate(&rings[index], &[]));
            }
            HatchStyleType::Outer => {
                let holes = child_rings(rings, &parents, index);
                triangles.extend(cut_triangles(&rings[index], &holes, &loose).0);
            }
            HatchStyleType::Normal => {
                append_parity(rings, &parents, text_boxes, &loose, index, &mut triangles, &mut area);
            }
        }
    }
    (triangles, area)
}

fn append_parity(
    rings: &[Vec<V>],
    parents: &[Option<usize>],
    text_boxes: &[bool],
    loose: &[&[V]],
    index: usize,
    out: &mut Vec<V>,
    area: &mut f64,
) {
    let (triangles, filled) = cut_triangles(&rings[index], &child_rings(rings, parents, index), loose);
    *area += filled;
    out.extend(triangles);
    for (child, parent) in parents.iter().enumerate() {
        if *parent == Some(index) {
            for (island, island_parent) in parents.iter().enumerate() {
                if *island_parent == Some(child) && !text_boxes[island] {
                    append_parity(rings, parents, text_boxes, loose, island, out, area);
                }
            }
        }
    }
}

fn child_rings<'a>(rings: &'a [Vec<V>], parents: &[Option<usize>], index: usize) -> Vec<&'a [V]> {
    parents
        .iter()
        .enumerate()
        .filter(|(_, parent)| **parent == Some(index))
        .map(|(child, _)| rings[child].as_slice())
        .collect()
}

fn triangulate(outer: &[V], holes: &[&[V]]) -> Vec<V> {
    if outer.len() < 3 {
        return Vec::new();
    }
    let mut data =
        Vec::with_capacity((outer.len() + holes.iter().map(|hole| hole.len()).sum::<usize>()) * 2);
    let mut hole_indices = Vec::new();
    for point in outer {
        data.push(point.x);
        data.push(point.y);
    }
    for hole in holes {
        if hole.len() < 3 {
            continue;
        }
        hole_indices.push(data.len() / 2);
        for point in *hole {
            data.push(point.x);
            data.push(point.y);
        }
    }
    let indices = crate::render::earcut(&data, &hole_indices);
    let z = outer[0].z;
    indices
        .into_iter()
        .map(|index| {
            let offset = index * 2;
            V {
                x: data[offset],
                y: data[offset + 1],
                z,
            }
        })
        .collect()
}

/// A point of `ring` that is not on `other`'s boundary, where inside and
/// outside can be told apart: loops of a hatch often share corners and
/// edges. A corner when one is clear, else the middle of an edge.
fn clear_of(ring: &[V], other: &[V]) -> Vector2 {
    let corners = ring.iter().map(|p| Vector2::new(p.x, p.y));
    let middles = (0..ring.len()).map(|i| {
        let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
        Vector2::new((a.x + b.x) / 2.0, (a.y + b.y) / 2.0)
    });
    corners
        .chain(middles)
        .find(|point| !on_boundary(other, *point))
        .unwrap_or(Vector2::new(ring[0].x, ring[0].y))
}

fn on_boundary(ring: &[V], point: Vector2) -> bool {
    (0..ring.len()).any(|i| {
        let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        let long = dx * dx + dy * dy;
        let along = if long > 0.0 {
            (((point.x - a.x) * dx + (point.y - a.y) * dy) / long).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (x, y) = (a.x + along * dx - point.x, a.y + along * dy - point.y);
        // A millionth of the edge: drawing coordinates can be in the millions.
        x * x + y * y <= (long * 1e-12).max(1e-12)
    })
}

fn parents_of(rings: &[Vec<V>], text_boxes: &[bool]) -> Vec<Option<usize>> {
    let mut parents = vec![None; rings.len()];
    for (index, ring) in rings.iter().enumerate() {
        let area = signed_area(ring).abs();
        let mut parent = None;
        let mut parent_area = f64::MAX;
        for (other, candidate) in rings.iter().enumerate() {
            if other == index || text_boxes[other] {
                continue;
            }
            let around = signed_area(candidate).abs();
            if around < parent_area && around > area && contains(candidate, clear_of(ring, candidate))
            {
                parent = Some(other);
                parent_area = around;
            }
        }
        parents[index] = parent;
    }
    parents
}

fn gradient_colors(
    hatch: &Hatch,
    points: &[Vector3],
    color_of: &dyn Fn(Color) -> [u8; 3],
) -> Vec<[u8; 3]> {
    let gradient = &hatch.gradient_color;
    let mut min = Vector2::new(f64::MAX, f64::MAX);
    let mut max = Vector2::new(f64::MIN, f64::MIN);
    for point in points {
        min.x = min.x.min(point.x);
        min.y = min.y.min(point.y);
        max.x = max.x.max(point.x);
        max.y = max.y.max(point.y);
    }
    let span = Vector2::new((max.x - min.x).max(1e-9), (max.y - min.y).max(1e-9));
    let center = Vector2::new((min.x + max.x) * 0.5, (min.y + max.y) * 0.5);
    let angle = gradient.angle;
    let direction = Vector2::new(angle.cos(), angle.sin());
    let name = gradient.name.to_ascii_uppercase();
    let radius = (span.x * span.x + span.y * span.y).sqrt() * 0.5;
    points
        .iter()
        .map(|point| {
            let place = Vector2::new(point.x, point.y);
            let mut t = match name.as_str() {
                "CYLINDER" | "INVCYLINDER" => {
                    let along =
                        (place.x - center.x) * direction.x + (place.y - center.y) * direction.y;
                    let across_x = place.x - center.x - direction.x * along;
                    let across_y = place.y - center.y - direction.y * along;
                    (across_x * across_x + across_y * across_y).sqrt() / radius
                }
                "SPHERICAL" | "HEMISPHERICAL" | "CURVED" | "INVSPHERICAL" | "INVHEMISPHERICAL"
                | "INVCURVED" => {
                    let dx = place.x - center.x;
                    let dy = place.y - center.y;
                    (dx * dx + dy * dy).sqrt() / radius
                }
                _ => {
                    let projected = (place.x - min.x) * direction.x.abs()
                        + (place.y - min.y) * direction.y.abs();
                    let extent = span.x * direction.x.abs() + span.y * direction.y.abs();
                    projected / extent.max(1e-9)
                }
            };
            if name.starts_with("INV") {
                t = 1.0 - t;
            }
            t = (t + gradient.shift).clamp(0.0, 1.0);
            sample_gradient(gradient, t, color_of)
        })
        .collect()
}

fn sample_gradient(
    gradient: &crate::entities::HatchGradientPattern,
    t: f64,
    color_of: &dyn Fn(Color) -> [u8; 3],
) -> [u8; 3] {
    if gradient.colors.is_empty() {
        return [255, 255, 255];
    }
    if gradient.colors.len() == 1 || gradient.is_single_color {
        let base = color_of(gradient.colors[0].color);
        let tint = gradient.color_tint.clamp(0.0, 1.0);
        return [
            lerp_u8(base[0], 255, tint * (1.0 - t)),
            lerp_u8(base[1], 255, tint * (1.0 - t)),
            lerp_u8(base[2], 255, tint * (1.0 - t)),
        ];
    }
    let mut stops: Vec<(f64, [u8; 3])> = gradient
        .colors
        .iter()
        .map(|stop| (stop.value, color_of(stop.color)))
        .collect();
    stops.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    if t <= stops[0].0 {
        return stops[0].1;
    }
    for pair in stops.windows(2) {
        if t <= pair[1].0 {
            let span = (pair[1].0 - pair[0].0).max(1e-9);
            let local = ((t - pair[0].0) / span) as f32;
            return [
                lerp_u8(pair[0].1[0], pair[1].1[0], local as f64),
                lerp_u8(pair[0].1[1], pair[1].1[1], local as f64),
                lerp_u8(pair[0].1[2], pair[1].1[2], local as f64),
            ];
        }
    }
    stops.last().map(|stop| stop.1).unwrap_or([255, 255, 255])
}

fn lerp_u8(from: u8, to: u8, t: f64) -> u8 {
    let t = t.clamp(0.0, 1.0);
    (from as f64 + (to as f64 - from as f64) * t).round() as u8
}

fn signed_area(ring: &[V]) -> f64 {
    let mut area = 0.0;
    for (index, point) in ring.iter().enumerate() {
        let next = ring[(index + 1) % ring.len()];
        area += point.x * next.y - next.x * point.y;
    }
    area * 0.5
}

/// Whether `inner` lies wholly inside `outer`: every vertex inside and no edge
/// crossing one of `outer`'s.
fn lies_within(inner: &[V], outer: &[V]) -> bool {
    let edges = |ring: &[V]| {
        let n = ring.len();
        (0..n).map(move |i| (ring[i], ring[(i + 1) % n])).collect::<Vec<_>>()
    };
    let outer_edges = edges(outer);
    inner
        .iter()
        .all(|point| contains(outer, Vector2::new(point.x, point.y)))
        && edges(inner).iter().all(|&(a, b)| {
            outer_edges
                .iter()
                .all(|&(c, d)| !segments_cross(a, b, c, d))
        })
}

/// Whether two rings share area: an edge of one crosses an edge of the
/// other, or one holds a vertex of the other.
fn overlaps(a: &[V], b: &[V]) -> bool {
    let inside = |ring: &[V], point: V| contains(ring, Vector2::new(point.x, point.y));
    let edge = |ring: &[V], i: usize| (ring[i], ring[(i + 1) % ring.len()]);
    inside(a, b[0])
        || inside(b, a[0])
        || (0..a.len()).any(|i| {
            let (p, q) = edge(a, i);
            (0..b.len()).any(|j| {
                let (r, s) = edge(b, j);
                segments_cross(p, q, r, s)
            })
        })
}

/// Whether segments `ab` and `cd` cross at a point inside both.
fn segments_cross(a: V, b: V, c: V, d: V) -> bool {
    let side = |p: V, q: V, r: V| (q.x - p.x) * (r.y - p.y) - (q.y - p.y) * (r.x - p.x);
    let (d1, d2) = (side(a, b, c), side(a, b, d));
    let (d3, d4) = (side(c, d, a), side(c, d, b));
    d1 * d2 < 0.0 && d3 * d4 < 0.0
}

fn contains(ring: &[V], point: Vector2) -> bool {
    if ring.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut previous = ring.len() - 1;
    for current in 0..ring.len() {
        let a = ring[current];
        let b = ring[previous];
        if (a.y > point.y) != (b.y > point.y) {
            let x = (b.x - a.x) * (point.y - a.y) / (b.y - a.y) + a.x;
            if point.x < x {
                inside = !inside;
            }
        }
        previous = current;
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// One outer ring and 428 holes, 470 pairs of which overlap, 1 782
    /// vertices in all. `earcutr` spent about 21 s on it and returned 914
    /// triangles; `earcut` returns all of them in well under a second.
    #[test]
    fn overlapping_holes_triangulate_fast_and_completely() {
        type Ring = Vec<[f64; 2]>;
        let (outer, holes): (Ring, Vec<Ring>) =
            serde_json::from_str(include_str!("../../tests/data/hatch_428_overlapping_holes.json"))
                .unwrap();
        assert_eq!(holes.len(), 428);
        assert_eq!(outer.len() + holes.iter().map(Vec::len).sum::<usize>(), 1_782);

        let ring = |points: &Ring| -> Vec<V> {
            points.iter().map(|p| V { x: p[0], y: p[1], z: 0.0 }).collect()
        };
        let outer = ring(&outer);
        let holes: Vec<Vec<V>> = holes.iter().map(ring).collect();
        let hole_refs: Vec<&[V]> = holes.iter().map(Vec::as_slice).collect();

        let start = Instant::now();
        let vertices = triangulate(&outer, &hole_refs);
        let elapsed = start.elapsed();
        let triangles = vertices.len() / 3;
        eprintln!("{triangles} triangles in {elapsed:?}");

        assert!(elapsed.as_secs_f64() < 1.0, "triangulation too slow: {elapsed:?}");
        assert_eq!(triangles, 2_509, "incomplete triangulation");
    }
}
