//! Places in the scene without the rounding of the large numbers on the way.
//!
//! A drawing far from its origin holds numbers of half a million and more, and
//! the scene is small: what a matrix adds and takes away again there is rounded
//! by more than the width within which AutoCAD takes a line for one on the edge
//! of a clip. Here the sums carry twice the digits and are rounded once, at the
//! end.

use crate::objects::SpatialFilter;
use crate::types::{Matrix3, Matrix4, Transform, Vector2, Vector3};

use super::clip_edge::ClipAxes;
use super::{ClipCorners, ClipKind};

/// A number, and what its rounding left out.
#[derive(Clone, Copy)]
struct Precise {
    value: f64,
    rest: f64,
}

impl Precise {
    fn sum(a: f64, b: f64) -> Self {
        let value = a + b;
        let of_b = value - a;
        Self { value, rest: (a - (value - of_b)) + (b - of_b) }
    }

    fn product(a: f64, b: f64) -> Self {
        let split = |v: f64| {
            let wide = v * 134_217_729.0;
            let high = wide - (wide - v);
            (high, v - high)
        };
        let value = a * b;
        let ((a, a_low), (b, b_low)) = (split(a), split(b));
        Self { value, rest: ((a * b - value) + a * b_low + a_low * b) + a_low * b_low }
    }

    fn plus(self, other: Self) -> Self {
        let sum = Self::sum(self.value, other.value);
        Self::sum(sum.value, sum.rest + self.rest + other.rest)
    }

    fn times(self, factor: f64) -> Self {
        let product = Self::product(self.value, factor);
        Self::sum(product.value, product.rest + self.rest * factor)
    }

    fn rounded(self) -> f64 {
        self.value + self.rest
    }
}

impl From<f64> for Precise {
    fn from(value: f64) -> Self {
        Self { value, rest: 0.0 }
    }
}

/// `row` of an affine matrix by a point.
fn across(row: &[f64; 4], point: [Precise; 3]) -> Precise {
    (0..3).filter(|index| row[*index] != 0.0)
        .fold(Precise::from(row[3]), |sum, index| sum.plus(point[index].times(row[index])))
}

fn is_affine(matrix: &Matrix4) -> bool {
    matrix.m[3] == [0.0, 0.0, 0.0, 1.0]
}

/// [`Transform::apply`], rounded once. What one transform places is then apart
/// by what it is apart in the drawing, also where the transform moves it by a
/// large number.
pub fn place_point(transform: &Transform, point: Vector3) -> Vector3 {
    let plain = transform.apply(point);
    if !is_affine(&transform.matrix) {
        return plain;
    }
    let from = [point.x, point.y, point.z].map(Precise::from);
    let [x, y, z] = [0, 1, 2].map(|row| across(&transform.matrix.m[row], from).rounded());
    let placed = Vector3::new(x, y, z);
    // Numbers near the end of the range have no room for the split.
    if x.is_finite() && y.is_finite() && z.is_finite() { placed } else { plain }
}

/// `inner.then(outer)`, rounded once: the transform of an insert's content by
/// that of the insert and that of the block it lies in.
pub fn place_within(inner: &Transform, outer: &Transform) -> Transform {
    let plain = inner.then(outer);
    if !is_affine(&inner.matrix) || !is_affine(&outer.matrix) {
        return plain;
    }
    let mut placed = plain;
    for (column, last) in [0.0, 0.0, 0.0, 1.0].into_iter().enumerate() {
        let from = [0, 1, 2].map(|row| Precise::from(inner.matrix.m[row][column]));
        for row in 0..3 {
            let mut by = outer.matrix.m[row];
            by[3] *= last;
            placed.matrix.m[row][column] = across(&by, from).rounded();
        }
    }
    if placed.matrix.m.iter().flatten().all(|value| value.is_finite()) { placed } else { plain }
}

/// The outline of the clip of a block or xref where `to_scene` places the
/// content of the clipped block, counterclockwise. By [`place_point`] and the
/// same `to_scene` the content lies to it as in the drawing. `None` for an
/// outline without an area. At a clip turned inside out see [`clip_hole`].
pub fn clip_corners(filter: &SpatialFilter, to_scene: &Transform) -> Option<ClipCorners> {
    let plane = ClipPlane::new(filter, to_scene)?;
    let kind = if filter.boundary_points.len() == 2 { ClipKind::TwoCorners } else { ClipKind::Polygon };
    plane.clip(kind, &filter.boundary_points)
}

/// As [`clip_corners`] for a clip turned inside out: `boundary` is that of
/// [`CadDocument::inverted_clip`](crate::CadDocument::inverted_clip).
pub fn clip_hole(filter: &SpatialFilter, boundary: &[Vector2], to_scene: &Transform) -> Option<ClipCorners> {
    ClipPlane::new(filter, to_scene)?.clip(ClipKind::InsideOut, boundary)
}

fn linear(matrix: &Matrix4) -> Matrix3 {
    let m = &matrix.m;
    Matrix3::from_rows([m[0][0], m[0][1], m[0][2]], [m[1][0], m[1][1], m[1][2]], [m[2][0], m[2][1], m[2][2]])
}

/// The inverse at any scale: [`Matrix3::inverse`] takes a block that is
/// inserted some thousand times as large for one without a volume.
fn inverse(matrix: &Matrix3) -> Option<Matrix3> {
    let [a, b, c] = matrix.m.map(|[x, y, z]| Vector3::new(x, y, z));
    let volume = a.dot(&b.cross(&c));
    let [x, y, z] = [b.cross(&c), c.cross(&a), a.cross(&b)].map(|column| column / volume);
    let inverse = Matrix3::from_rows([x.x, y.x, z.x], [x.y, y.y, z.y], [x.z, y.z, z.z]);
    inverse.m.iter().flatten().all(|value| value.is_finite()).then_some(inverse)
}

impl ClipAxes {
    /// A point in the plane, where `to_block` leads from it to the content of
    /// the clipped block. `None` where there is no way back from that.
    pub(super) fn from_block(&self, to_block: &Transform, point: Vector3) -> Option<Vector2> {
        let to_original = self.to_original.as_ref()?;
        let point = [point.x, point.y, point.z].map(Precise::from);
        let moved = [self.moved.x, self.moved.y, self.moved.z];
        let block = [0, 1, 2].map(|row| across(&to_block.matrix.m[row], point).plus((-moved[row]).into()));
        let original = [0, 1, 2].map(|row| {
            let [x, y, z] = to_original.m[row];
            across(&[x, y, z, 0.0], block)
        });
        let at = |row: usize, stored: f64| across(&self.to_clip[row], original).plus((-stored).into()).rounded();
        Some(Vector2::new(at(0, self.stored.x), at(1, self.stored.y)))
    }
}

/// The plane in which a clip is stored, and the way from there to the scene.
pub(super) struct ClipPlane<'a> {
    to_original: Matrix3,
    offset: [f64; 3],
    to_clip: [[f64; 4]; 2],
    to_block: Matrix4,
    to_scene: &'a Transform,
    /// X and Y of the plane in the scene.
    axes: [Vector2; 2],
    /// How far rounding can move its corners against the content. Zero where
    /// the clip was not turned when it was made.
    noise: f64,
}

impl<'a> ClipPlane<'a> {
    pub(super) fn new(filter: &SpatialFilter, to_scene: &'a Transform) -> Option<Self> {
        // The stored matrices both start in the parent space at clip creation.
        // Undo the world-to-clip map, then apply the original inverse INSERT
        // before placing the boundary in the current block instance.
        let m = &filter.clip_bound_transform.m;
        let to_clip = linear(&filter.clip_bound_transform);
        let to_original = inverse(&to_clip)?;
        let offset = [m[0][3], m[1][3], m[2][3]];
        let to_block = filter.inverse_block_transform;
        let square = to_clip.m.iter().flatten().all(|v| [0.0, 1.0, -1.0].contains(v))
            && to_block.m[..3].iter().all(|row| row[..3].iter().filter(|v| **v != 0.0).count() == 1);
        let size = |row: &[f64; 4]| row[0].abs() + row[1].abs() + row[2].abs();
        let largest = |values: [f64; 3]| values.into_iter().fold(0.0, |most: f64, v| most.max(v.abs()));
        let far = largest(offset) * largest([0, 1, 2].map(|row| size(&to_block.m[row])))
            + largest([0, 1, 2].map(|row| to_block.m[row][3]));
        let scene = &to_scene.matrix.m;
        let noise = if square { 0.0 } else { f64::EPSILON * size(&scene[0]).max(size(&scene[1])) * far };
        let axes = [Vector3::UNIT_X, Vector3::UNIT_Y].map(|axis| {
            let axis = to_scene.matrix.transform_direction(to_block.transform_direction(to_original * axis));
            Vector2::new(axis.x, axis.y)
        });
        Some(Self { to_original, offset, to_clip: [m[0], m[1]], to_block, to_scene, axes, noise })
    }

    /// The cut through `points`, with the plane they are stored in.
    pub(super) fn clip(&self, kind: ClipKind, points: &[Vector2]) -> Option<ClipCorners> {
        let mut clip = ClipCorners::new(kind, self.outline(points)?);
        let [x, y] = self.axes;
        let area = x.cross(&y);
        (clip.unit, clip.noise) = (x.length().max(y.length()), self.noise);
        let mut corners: Vec<Vector2> = points.iter().map(|corner| *corner - points[0]).collect();
        corners.dedup();
        if corners.last() == Some(&Vector2::ZERO) {
            corners.pop();
        }
        let first = self.place(points[0]);
        clip.plane = ClipAxes {
            corners,
            first: [Vector2::new(first[0].value, first[1].value), Vector2::new(first[0].rest, first[1].rest)],
            back: [Vector2::new(y.y, -y.x) / area, Vector2::new(-x.y, x.x) / area],
            axes: self.axes,
            moved: Vector3::new(self.to_block.m[0][3], self.to_block.m[1][3], self.to_block.m[2][3]),
            to_original: inverse(&linear(&self.to_block)),
            to_scene: self.to_scene.clone(),
            to_clip: self.to_clip,
            stored: points[0],
        };
        Some(clip)
    }

    fn corner(&self, corner: Vector2) -> Vector2 {
        let [x, y] = self.place(corner).map(Precise::rounded);
        Vector2::new(x, y)
    }

    fn place(&self, corner: Vector2) -> [Precise; 2] {
        let from = [corner.x, corner.y, 0.0];
        let from = [0, 1, 2].map(|index| Precise::sum(from[index], -self.offset[index]));
        let original = [0, 1, 2].map(|row| {
            let [x, y, z] = self.to_original.m[row];
            across(&[x, y, z, 0.0], from)
        });
        let block = [0, 1, 2].map(|row| across(&self.to_block.m[row], original));
        [0, 1].map(|row| across(&self.to_scene.matrix.m[row], block))
    }

    /// The outline through `points`, counterclockwise and no corner twice in a
    /// row. Two points are the corners of a rectangle.
    pub(super) fn outline(&self, points: &[Vector2]) -> Option<Vec<Vector2>> {
        let mut outline: Vec<Vector2> = match points {
            [] | [_] => return None,
            [low, high] => super::clip::rectangle(*low, *high).into_iter().map(|point| self.corner(point)).collect(),
            polygon => polygon.iter().map(|point| self.corner(*point)).collect(),
        };
        outline.dedup();
        if outline.last() == outline.first() {
            outline.pop();
        }
        if outline.len() < 3 || !outline.iter().all(|p| p.x.is_finite() && p.y.is_finite()) {
            return None;
        }
        let area: f64 = outline.iter().zip(outline.iter().cycle().skip(1)).map(|(a, b)| a.x * b.y - b.x * a.y).sum();
        if area < 0.0 {
            outline.reverse();
        }
        (area != 0.0).then_some(outline)
    }
}
