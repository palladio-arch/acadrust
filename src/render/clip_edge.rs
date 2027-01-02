//! What AutoCAD plots of a straight piece that lies along the edges of what
//! cuts it.

use crate::types::{Matrix3, Transform, Vector2, Vector3};

use super::placing::{place_point, place_within};
use super::polygon_cut::{xy, PolygonCut};
use super::ClipSense;

/// A piece is on a level or an upright edge up to this far off it, in units of
/// the plane of the clip.
const ON_EDGE: f64 = 1.0005e-10;

/// A corner counts as on a line while its distance times the length of the
/// line is no more than this, in units of that plane. So a long piece goes by
/// where it lies sooner than a short one.
const ON_LINE: f64 = 1e-6;

/// A clip stored as two corners has no such width: what is off its edge to the
/// outside is outside. All there is is AutoCAD's own rounding: up to the first
/// a piece is still on the edge, from the last on it is not.
const ON_RECTANGLE: [f64; 3] = [3e-12, 5e-12, 9e-12];

/// How far off the side of a window a line lies on it, in units of the scene.
const AT_WINDOW: f64 = 1e-8;

/// What is shorter than this counts for nothing along a piece.
const SHORT: f64 = 1e-6;

/// What cuts a piece, for what becomes of one along its edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipKind {
    /// The clip of a block or xref stored as a polygon, also as a rectangle
    /// with four corners.
    Polygon,
    /// One stored as the two corners of a rectangle: what lies along its edges
    /// is plotted.
    TwoCorners,
    /// One turned inside out, whose polygon is the hole. What lies along its
    /// edges is left out.
    InsideOut,
    /// A viewport, or the edge of the paper. What lies along it is left out.
    Window,
}

/// Where the edges lie that cut a piece, in the scene.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ClipCorners {
    pub kind: ClipKind,
    pub corners: Vec<Vector2>,
    /// The length of a unit of the plane that holds the corners. In it AutoCAD
    /// measures how near a piece is to an edge.
    pub unit: f64,
    /// How far rounding can have moved the corners against what they cut.
    pub noise: f64,
    pub(super) plane: ClipAxes,
}

/// The plane in which the corners are stored: what AutoCAD does along their
/// edges goes by its axes and its numbers.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ClipAxes {
    /// The corners as they are stored, from the first one.
    pub corners: Vec<Vector2>,
    /// The first corner in the scene, and what its rounding left out.
    pub first: [Vector2; 2],
    /// From the scene to the plane, by rows.
    pub back: [Vector2; 2],
    /// X and Y of the plane in the scene.
    pub axes: [Vector2; 2],
    /// From the content of the clipped block to the plane, with no way through
    /// the scene: less `moved`, by `to_original`, then by the rows of `to_clip`
    /// and less the first corner as it is stored.
    pub moved: Vector3,
    pub to_original: Option<Matrix3>,
    pub to_clip: [[f64; 4]; 2],
    pub stored: Vector2,
    /// From the content of the clipped block to the scene.
    pub to_scene: Transform,
}

/// A straight piece in the plane of a clip, from the first corner.
#[derive(Clone, Copy)]
pub(super) struct Piece {
    from: Vector2,
    to: Vector2,
    /// How far rounding can have moved it.
    noise: f64,
    /// The same for one that runs along an axis of the plane.
    level_noise: f64,
}

/// How near is on what: see [`Outline`].
#[derive(Clone, Copy)]
struct Widths {
    on: f64,
    slack: f64,
    /// On the edge of a clip of two corners.
    two: f64,
}

impl ClipCorners {
    /// Corners in a plane that is the scene itself.
    pub fn new(kind: ClipKind, corners: Vec<Vector2>) -> Self {
        let first = corners.first().copied().unwrap_or(Vector2::ZERO);
        let plane = ClipAxes {
            corners: corners.iter().map(|corner| *corner - first).collect(),
            first: [first, Vector2::ZERO],
            back: [Vector2::UNIT_X, Vector2::UNIT_Y],
            axes: [Vector2::UNIT_X, Vector2::UNIT_Y],
            moved: Vector3::ZERO,
            to_original: Some(Matrix3::identity()),
            to_clip: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0]],
            stored: first,
            to_scene: Transform::identity(),
        };
        Self { kind, corners, unit: 1.0, noise: 0.0, plane }
    }

    /// How far a piece may be off an edge to lie on it, in the scene.
    pub(super) fn on_edge(&self, a: Vector2, b: Vector2) -> f64 {
        let least = match self.kind {
            // Here it is the plotter's dots that count, not the drawing.
            ClipKind::Window => AT_WINDOW,
            _ if self.plane.corners.len() == 2 => ON_RECTANGLE[1] * self.unit,
            _ => ON_EDGE * self.unit,
        };
        least + self.noise + rounding(a, b)
    }

    /// How far off an edge a piece of this length may go otherwise than by its
    /// place, in the scene.
    pub(super) fn beside(&self, length: f64) -> f64 {
        let least = if self.kind == ClipKind::Window { AT_WINDOW } else { 0.0 };
        least + ON_LINE * self.unit / (length / self.unit).min(1.0) + 2.0 * self.noise
    }

    /// The piece between two points of the scene.
    pub(super) fn scene_piece(&self, a: Vector2, b: Vector2) -> Piece {
        let noise = (self.noise + rounding(a, b)) / self.unit;
        Piece { from: self.in_plane(a), to: self.in_plane(b), noise, level_noise: noise }
    }

    /// The piece between two points of a drawing, as it holds them. `to_block`
    /// leads from where they stand to the content of the clipped block.
    pub(super) fn piece(&self, to_block: &Transform, start: Vector3, end: Vector3) -> Piece {
        let Some((from, to)) = self.plane.from_block(to_block, start).zip(self.plane.from_block(to_block, end)) else {
            let [a, b] = [start, end].map(|point| xy(place_point(&place_within(to_block, &self.plane.to_scene), point)));
            return self.scene_piece(a, b);
        };
        let m = &to_block.matrix.m;
        let nested = if *to_block == Transform::identity() { 0.0 } else { m[0][3].abs().max(m[1][3].abs()) };
        let mut level_noise = self.noise / self.unit + 2.0 * f64::EPSILON * nested;
        if self.kind == ClipKind::Window {
            level_noise += rounding(Vector2::new(start.x, start.y), Vector2::new(end.x, end.y));
        }
        // A limit beside a large number goes by the steps of that number.
        let steps = 0.25 * rounding(self.plane.stored + from, self.plane.stored + to);
        Piece { from, to, noise: level_noise + steps + rounding(from, to), level_noise }
    }

    /// Where the piece lies in the scene.
    fn in_scene(&self, piece: &Piece) -> [Vector2; 2] {
        let [x, y] = self.plane.axes;
        [piece.from, piece.to].map(|point| self.plane.first[0] + x * point.x + y * point.y)
    }

    /// Of a piece beside an edge of the clip of a block or xref what is left, in
    /// shares of it.
    pub(super) fn left(&self, piece: &Piece) -> Vec<[f64; 2]> {
        let length = (piece.to - piece.from).length();
        let mut left = self.left_by(piece, piece.widths());
        for end in left.iter_mut().flatten() {
            *end = if (*end - length).abs() <= 1e-12 * length { 1.0 } else { *end / length };
        }
        left
    }

    /// Whether what [`Self::left`] gives can be wrong: another answer a little
    /// to either side of where the piece lies, or a corner in the middle of the
    /// side it lies along.
    fn is_uncertain(&self, piece: &Piece) -> bool {
        let left = self.left_by(piece, piece.widths());
        if self.meets_straight_corner(piece.from, piece.to) {
            return true;
        }
        let about = 0.02 * ON_EDGE + 2.0 * piece.noise;
        let [sure, _, off] = ON_RECTANGLE;
        [((ON_EDGE - about).max(0.0), (sure - piece.level_noise).max(0.0)), (ON_EDGE + about, off + piece.level_noise)].into_iter().any(|(on, two)| {
            [-piece.noise, piece.noise].into_iter().any(|slack| {
                let other = self.left_by(piece, Widths { on, slack, two });
                other.len() != left.len() || other.iter().flatten().zip(left.iter().flatten()).any(|(a, b)| (a - b).abs() > 10.0 * SHORT)
            })
        })
    }

    /// As [`Self::left`], as distances in the plane.
    fn left_by(&self, piece: &Piece, widths: Widths) -> Vec<[f64; 2]> {
        let (from, to) = (piece.from, piece.to);
        let length = (to - from).length();
        let (left, neither) = if let [a, b] = self.plane.corners[..] {
            (inside_rectangle(a, b, from, to, widths.two), false)
        } else {
            let mut outline = self.outline(widths.on, widths.slack);
            outline.inside_out = self.kind == ClipKind::InsideOut;
            (outline.left(from, to), outline.inside_out && outline.drops_both_ways(from, to))
        };
        if self.kind != ClipKind::InsideOut {
            return left;
        }
        let mut rest = Vec::new();
        let mut at = 0.0;
        for [low, high] in left.into_iter().chain([[length, length]]).filter(|_| !neither) {
            if low - at > SHORT {
                rest.push([at, low]);
            }
            at = high;
        }
        rest
    }

    /// Whether the piece lies along a side of the clip that has a corner in its
    /// middle. Of some such pieces AutoCAD plots other parts than
    /// [`Outline::beside`] says.
    fn meets_straight_corner(&self, from: Vector2, to: Vector2) -> bool {
        let outline = self.outline(ON_EDGE, 0.0);
        let corners = outline.corners;
        if corners.len() == 2 {
            return false;
        }
        let along = |corner: Vector2| outline.side(from, to, corner) == 0;
        (0..corners.len()).any(|index| {
            let (before, corner, next) = (corners[index], corners[(index + 1) % corners.len()], corners[(index + 2) % corners.len()]);
            (corner - before).dot(&(next - corner)) > 0.0 && along(before) && along(corner) && along(next)
        })
    }

    fn outline(&self, on: f64, slack: f64) -> Outline<'_> {
        Outline { corners: &self.plane.corners, on, slack, inside_out: false }
    }

    fn in_plane(&self, point: Vector2) -> Vector2 {
        let [first, rest] = self.plane.first;
        let from = (point - first) - rest;
        Vector2::new(self.plane.back[0].dot(&from), self.plane.back[1].dot(&from))
    }
}

impl Piece {
    /// Whether it is the same one, but for rounding.
    pub(super) fn is_near(&self, other: &Self) -> bool {
        let near = 1e-7 + 4.0 * (self.noise + other.noise);
        (self.from - other.from).length() <= near && (self.to - other.to).length() <= near
    }

    fn widths(&self) -> Widths {
        Widths { on: ON_EDGE + self.noise, slack: 0.0, two: ON_RECTANGLE[1] + self.level_noise }
    }
}

/// A straight piece against the outline of a clip: see [`clip_edge_line`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ClipEdgeLine {
    /// What is plotted of the piece, as distances from its start, in order.
    pub plotted: Vec<[f64; 2]>,
    /// Some of the piece lies on an edge, or so near to one that AutoCAD may
    /// take it otherwise than by its place.
    pub along_edge: bool,
    /// The piece lies along an edge, and `plotted` can be wrong: by the last
    /// digits, or as no rule is known.
    pub uncertain: bool,
    /// An end of the piece lies at a corner of the clip.
    pub ends_at_corner: bool,
    /// The piece goes on past a corner of the clip without lying along an edge
    /// there. What AutoCAD plots then is not known.
    pub through_corner: bool,
}

/// What AutoCAD plots of the straight piece from `start` to `end`, a LINE,
/// one side of a polyline or one dash, that `clip` cuts.
///
/// Both are points of the drawing as it holds them, for an entity with a plane
/// of its own in the world. `to_block` leads from the block they stand in to
/// the content of the clipped one: the identity for what lies in that itself,
/// and for blocks further in their inserts, each by
/// [`place_within`](super::place_within). So how far a piece is off an edge is
/// not lost in the rounding of the scene.
///
/// At a [`ClipKind::Polygon`] a piece on one edge alone is left out. One that
/// goes on inside, past a corner that turns inwards, is plotted with its part
/// on the edge. Of one that comes from outside or leaves the clip, the
/// direction decides, and where the outline goes on from the edge: the part
/// inside is left, with or without that on the edge, or only the part outside.
/// Just beside an edge it also matters which way the edge looks, and a piece
/// can be left out, whole or cut, on either side.
pub fn clip_edge_line(clip: &ClipCorners, to_block: &Transform, start: Vector3, end: Vector3) -> ClipEdgeLine {
    let piece = clip.piece(to_block, start, end);
    let [start, end] = clip.in_scene(&piece);
    let sense = if clip.kind == ClipKind::InsideOut { ClipSense::KeepOutside } else { ClipSense::KeepInside };
    let cut = PolygonCut::new(&clip.corners, sense).with_edge_lines(Some(clip.clone()));
    let length = (end - start).length();
    let mut plotted = Vec::new();
    cut.parts(start, end, || piece, &mut Vec::new(), |from, to| plotted.push([from * length, to * length]));
    let gap = cut.gap_beside(start, end);
    let near = clip.on_edge(start, end).max(SHORT * clip.unit);
    let at_corner = |point: Vector2| clip.corners.iter().any(|corner| (point - *corner).length() <= near);
    let past = |corner: &Vector2| {
        let at = (end - start).dot(&(*corner - start)) / length;
        at > near && at < length - near && ((end - start).cross(&(*corner - start)) / length).abs() <= near
    };
    ClipEdgeLine {
        plotted,
        along_edge: gap.is_some(),
        uncertain: gap.is_some_and(|gap| match clip.kind {
            ClipKind::Polygon | ClipKind::TwoCorners | ClipKind::InsideOut => clip.is_uncertain(&piece),
            // A line within a dot of the plotter of the side can go either way.
            ClipKind::Window => gap > (ON_EDGE * clip.unit - clip.noise - rounding(start, end)).max(0.0),
        }),
        ends_at_corner: at_corner(start) || at_corner(end),
        through_corner: gap.is_none() && clip.corners.iter().any(past),
    }
}

/// How far a piece and an edge beside it are apart by the last digits of their
/// places.
pub(super) fn rounding(a: Vector2, b: Vector2) -> f64 {
    2.0 * f64::EPSILON * a.x.abs().max(a.y.abs()).max(b.x.abs()).max(b.y.abs())
}

/// Whether a piece runs towards the larger x, an upright one towards the
/// larger y. `along` is its direction.
fn rises(along: Vector2) -> bool {
    if along.x.abs() > 1e-9 { along.x > 0.0 } else { along.y > 0.0 }
}

/// The part of the piece in the rectangle with the opposite corners `p` and
/// `q`, its edges with it.
fn inside_rectangle(p: Vector2, q: Vector2, from: Vector2, to: Vector2, within: f64) -> Vec<[f64; 2]> {
    let (mut low, mut high) = (0.0_f64, 1.0_f64);
    for (p, q, from, to) in [(p.x, q.x, from.x, to.x), (p.y, q.y, from.y, to.y)] {
        let (least, most) = (p.min(q), p.max(q));
        let way = to - from;
        if from.min(to) >= least - within && from.max(to) <= most + within {
            continue;
        }
        let (a, b) = ((least - from) / way, (most - from) / way);
        if from.max(to) < least - within || from.min(to) > most + within {
            return Vec::new();
        }
        (low, high) = (low.max(a.min(b)), high.min(a.max(b)));
    }
    let length = (to - from).length();
    if (high - low) * length > SHORT { vec![[low * length, high * length]] } else { Vec::new() }
}

/// The outline of a clip in its own plane, and how near what is on it.
///
/// What is left of a piece was found by measuring what AutoCAD plots, not by
/// how it gets there. Where a level or upright edge lies exactly under the
/// piece, or a slanted one about, [`Course`] says it, and else [`Self::beside`].
struct Outline<'a> {
    corners: &'a [Vector2],
    /// See [`ON_EDGE`].
    on: f64,
    /// How much farther than [`ON_LINE`] allows, for every unit of length.
    slack: f64,
    /// What lies beyond the outermost edge is not put aside first where the
    /// clip is turned inside out.
    inside_out: bool,
}

/// A stretch of the outline from a corner beside a line to the next one beside
/// it, over those on the line.
struct Chain {
    from: usize,
    over: Vec<usize>,
    to: usize,
}

impl Outline<'_> {
    fn edges(&self) -> impl Iterator<Item = (Vector2, Vector2)> + '_ {
        self.corners.iter().copied().zip(self.corners.iter().copied().cycle().skip(1)).filter(|(p, q)| p != q)
    }

    /// The side of the line from `a` to `b` that `point` is on.
    fn side(&self, a: Vector2, b: Vector2, point: Vector2) -> i8 {
        let (line, to) = (b - a, point - a);
        self.sign(line.cross(&to), line.length() + to.length())
    }

    fn sign(&self, product: f64, length: f64) -> i8 {
        if product.abs() <= ON_LINE + self.slack * length { 0 } else if product > 0.0 { 1 } else { -1 }
    }

    fn chains(&self, sides: &[i8]) -> Vec<Chain> {
        let count = sides.len();
        let Some(first) = sides.iter().position(|side| *side != 0) else { return Vec::new(); };
        let mut chains = Vec::new();
        let mut from = first;
        loop {
            let over: Vec<usize> = (1..count).map(|step| (from + step) % count).take_while(|corner| sides[*corner] == 0).collect();
            let to = (from + over.len() + 1) % count;
            chains.push(Chain { from, over, to });
            from = to;
            if from == first {
                return chains;
            }
        }
    }

    /// The edges on a line, each with its two corners and whether the outline
    /// leaves it on another side than it came. A corner on the line counts as
    /// another side than one off it.
    fn on_line(sides: &[i8]) -> impl Iterator<Item = (usize, usize, bool)> + '_ {
        let count = sides.len();
        (0..count).map(move |from| (from, (from + 1) % count)).filter(|(from, to)| sides[*from] == 0 && sides[*to] == 0)
            .map(move |(from, to)| (from, to, sides[(from + count - 1) % count] != sides[(to + 1) % count]))
    }

    fn on_side(&self, p: Vector2, q: Vector2, point: Vector2) -> bool {
        let between = |p: f64, q: f64, at: f64| at >= p.min(q) - self.on && at <= p.max(q) + self.on;
        between(p.x, q.x, point.x) && between(p.y, q.y, point.y) && self.side(p, q, point) == 0
    }

    fn place(&self, point: Vector2) -> Place {
        if self.edges().any(|(p, q)| self.on_side(p, q, point)) {
            Place::On
        } else if self.holds(point) {
            Place::Inside
        } else {
            Place::Outside
        }
    }

    /// By a level ray to one unit beyond the outline on the left. Corners on it
    /// are passed over. Where the outline runs along the ray and leaves it on
    /// the other side, that counts once, however often it happens.
    fn holds(&self, point: Vector2) -> bool {
        let reach = |of: fn(&Vector2) -> f64| self.corners.iter().map(of)
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), at| (low.min(at), high.max(at)));
        let ((left, right), (low, high)) = (reach(|p| p.x), reach(|p| p.y));
        let beyond = point.x < left - self.on || point.x > right + self.on || point.y < low - self.on || point.y > high + self.on;
        if beyond && !self.inside_out {
            return false;
        }
        let ray = point.x - (left - 1.0);
        let sides: Vec<i8> = self.corners.iter().map(|corner| self.sign((corner.y - point.y) * ray, ray)).collect();
        let mut along = Self::on_line(&sides)
            .any(|(a, b, over)| over && self.corners[a].x.min(self.corners[b].x) <= point.x + self.on);
        let mut crossed = false;
        for Chain { from, over, to } in self.chains(&sides) {
            let (a, b) = (self.corners[from], self.corners[to]);
            if (a.y > point.y) == (b.y > point.y) {
                continue;
            }
            match over[..] {
                [] => {
                    let (low, high) = if a.y < b.y { (a, b) } else { (b, a) };
                    crossed ^= self.side(low, high, point) < 0;
                }
                [corner] => along |= self.corners[corner].x <= point.x + self.on,
                _ => {}
            }
        }
        crossed != along
    }

    /// Whether an edge that slants passes through `point`.
    fn slants_at(&self, point: Vector2) -> bool {
        self.edges().any(|(p, q)| (p.x - q.x).abs() > self.on && (p.y - q.y).abs() > self.on && self.on_side(p, q, point))
    }

    /// A piece towards the larger x that ends inside and begins beside an edge
    /// that rises to the right, on the right of it, is left out.
    fn begins_right_of_slant(&self, a: Vector2, b: Vector2) -> bool {
        b.x > a.x && self.edges().any(|(p, q)| {
            let (low, high) = if p.x < q.x { (p, q) } else { (q, p) };
            let edge = high - low;
            edge.x > self.on && edge.y > self.on && self.on_side(p, q, a)
                && -edge.cross(&(a - low)) * edge.y / edge.length_squared() > 2e-10
        }) && self.place(b) == Place::Inside
    }

    /// Whether neither the clip nor the same one turned inside out leaves
    /// anything of the piece: it lies along a side with both ends on the
    /// outline.
    fn drops_both_ways(&self, a: Vector2, b: Vector2) -> bool {
        let length = (b - a).length();
        [a, b].into_iter().all(|end| self.edges().any(|(p, q)| self.on_side(p, q, end))) && self.edges().any(|(p, q)| {
            let side = (q - p).length();
            [a, b].into_iter().all(|end| {
                let (at, off) = ((q - p).dot(&(end - p)) / side, (q - p).cross(&(end - p)) / side);
                off.abs() * length <= ON_LINE && (-0.1 * SHORT..=side + 0.1 * SHORT).contains(&at)
            })
        })
    }

    /// What is left of the piece from `a` to `b`.
    fn left(&self, a: Vector2, b: Vector2) -> Vec<[f64; 2]> {
        let beyond = |of: fn(&Vector2) -> f64| {
            let (low, high) = self.corners.iter().map(of).fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), at| (low.min(at), high.max(at)));
            of(&a).max(of(&b)) < low - self.on || of(&a).min(of(&b)) > high + self.on
        };
        if !self.inside_out && (beyond(|p| p.x) || beyond(|p| p.y)) {
            return Vec::new();
        }
        let under: Vec<(Vector2, Vector2)> = self.edges().filter(|(p, q)| self.side(a, b, *p) == 0 && self.side(a, b, *q) == 0).collect();
        let on = |edge: f64, at: f64| (at - edge).abs() <= self.on;
        let straight = under.iter().find_map(|(p, q)| {
            if on(p.x, q.x) { Some(on(p.x, a.x) && on(p.x, b.x)) } else { on(p.y, q.y).then(|| on(p.y, a.y) && on(p.y, b.y)) }
        });
        let on_edge = match straight {
            Some(true) if under.iter().any(|(_, p)| under.iter().any(|(q, _)| p == q)) => return self.beside(a, b, true),
            Some(on_edge) => on_edge,
            None if !under.is_empty() && (self.slants_at(a) || self.slants_at(b)) => {
                if self.begins_right_of_slant(a, b) {
                    return Vec::new();
                }
                true
            }
            None => false,
        };
        if on_edge {
            if let Some(course) = Course::new(self.corners, a, b, SHORT) {
                return course.plotted();
            }
        }
        self.beside(a, b, false)
    }

    /// What is left of a piece that lies on no edge, but so close to one that
    /// its ends may count as on it, or, where `upon` is set, of one on a side
    /// with a corner in its middle. The end it starts to count from decides for
    /// all of it up to the next edge that it really crosses. An end at a corner
    /// counts by where the piece goes from there, and an edge that lies behind
    /// the end counts half.
    fn beside(&self, a: Vector2, b: Vector2, upon: bool) -> Vec<[f64; 2]> {
        const AT: f64 = 0.1 * SHORT;
        let length = (b - a).length();
        let along = (b - a) / length;
        let rises = rises(along);
        let at: Vec<f64> = self.corners.iter().map(|corner| along.dot(&(*corner - a))).collect();
        let within = |s: f64| s > AT && s < length - AT;
        let sides: Vec<i8> = self.corners.iter().map(|corner| self.side(a, b, *corner)).collect();
        let mut passes: Vec<(f64, u32)> = Vec::new();
        for Chain { from, over, to } in self.chains(&sides) {
            if sides[from] == sides[to] {
                continue;
            }
            match over[..] {
                [] => {
                    let [off, next] = [from, to].map(|corner| (b - a).cross(&(self.corners[corner] - a)));
                    passes.push((at[from] + (at[to] - at[from]) * off / (off - next), 2));
                }
                [corner] => passes.push((at[corner], 2)),
                _ => {}
            }
        }
        for (from, to, _) in Self::on_line(&sides).filter(|edge| edge.2) {
            passes.extend([(at[from], 1), (at[to], 1)]);
        }
        passes.retain(|(s, _)| within(*s));
        let (first, last) = (self.place(a), self.place(b));
        // Corners between two edges on the line.
        let between: Vec<f64> = Self::on_line(&sides).map(|edge| edge.0)
            .filter(|corner| sides[(corner + sides.len() - 1) % sides.len()] == 0).map(|corner| at[corner]).collect();
        let (mut behind_start, mut behind) = (false, 0);
        for (from, to, _) in Self::on_line(&sides).filter(|edge| edge.2) {
            for (near, far) in [(at[from], at[to]), (at[to], at[from])] {
                if between.contains(&near) {
                    continue;
                }
                if near.abs() <= AT && far < 0.0 && first != Place::On {
                    behind_start = true;
                    behind += 1;
                } else if (near - length).abs() <= AT && far > length {
                    behind += 1;
                }
            }
        }
        // The middle of the piece up to the first corner on it from one end.
        let middle = |forward: bool| {
            let marks = at.iter().zip(&sides).filter(|(s, side)| **side == 0 && within(**s)).map(|(s, _)| *s)
                .chain(passes.iter().map(|pass| pass.0));
            let s = if forward { marks.fold(f64::INFINITY, f64::min).min(length) } else { marks.fold(0.0, f64::max) + length };
            self.place(a + along * (s * 0.5))
        };
        let all = |whole: bool| if whole { vec![[0.0, length]] } else { Vec::new() };
        if passes.iter().map(|pass| pass.1).sum::<u32>() + behind < 2 {
            return all(match first {
                Place::Inside => true,
                Place::Outside => false,
                Place::On if self.begins_right_of_slant(a, b) => false,
                Place::On if passes.is_empty() => {
                    upon && between.iter().any(|s| s.abs() <= AT || (s - length).abs() <= AT)
                        || self.place(a + along * (length * 0.5)) == Place::Inside
                }
                Place::On => match if rises { first } else { last } {
                    Place::Inside => true,
                    Place::On => middle(rises) == Place::Inside,
                    Place::Outside => false,
                },
            });
        }
        let half = behind > 0 || passes.iter().any(|pass| pass.1 == 1);
        let forward = rises || !half;
        let (begins, other, start) = if forward { (first, last, a) } else { (last, first, b) };
        let mut halves = if begins == Place::Inside { 2 } else { 0 };
        if begins == Place::On && !upon {
            let lies = || Self::on_line(&sides).any(|(from, to, _)| at[from].max(at[to]).min(length) - at[from].min(at[to]).max(0.0) > AT);
            let counts = self.slants_at(start) || match middle(forward) {
                Place::Inside => half || rises || !lies(),
                Place::On => rises,
                Place::Outside => false,
            };
            halves = if counts && !self.begins_right_of_slant(a, b) { 2 } else { 0 };
        }
        if forward && behind_start && begins != Place::On {
            halves += 1;
        }
        if passes.is_empty() {
            return all(halves / 2 % 2 == 1);
        }
        if begins == Place::On && upon {
            halves = if other == Place::Outside { 0 } else { 2 };
        }
        passes.sort_by(|a, b| if forward { a.0.total_cmp(&b.0) } else { b.0.total_cmp(&a.0) });
        let (mut from, to) = if forward { (0.0, length) } else { (length, 0.0) };
        let mut parts = Vec::new();
        for (s, step) in passes {
            if halves / 2 % 2 == 1 {
                parts.push([from.min(s), from.max(s)]);
            }
            halves += step;
            from = s;
        }
        if halves / 2 % 2 == 1 {
            parts.push([from.min(to), from.max(to)]);
        }
        joined(parts)
    }
}

/// `parts` in order, without the short ones and the short gaps.
fn joined(mut parts: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    parts.retain(|[low, high]| high - low > SHORT);
    parts.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]));
    parts.dedup_by(|next, last| {
        let joined = next[0] - last[1] < SHORT;
        if joined {
            last[1] = next[1];
        }
        joined
    });
    parts
}

#[derive(Clone, Copy, PartialEq)]
enum Place {
    Inside,
    On,
    Outside,
}

/// The line of a piece through the outline of a clip, in distances from the
/// start of the piece.
struct Course<'a> {
    corners: &'a [Vector2],
    start: Vector2,
    along: Vector2,
    length: f64,
    within: f64,
    /// Edges on the line, where the outline goes on to its other side.
    over: Vec<[f64; 2]>,
    /// Edges on the line, where it comes back to the side it came from.
    back: Vec<[f64; 2]>,
    /// Where the outline crosses the line.
    crossed: Vec<f64>,
}

impl<'a> Course<'a> {
    /// `corners` holds no point twice in a row. `None` for a piece without a
    /// length, or an outline without an area beside it.
    fn new(corners: &'a [Vector2], start: Vector2, end: Vector2, within: f64) -> Option<Self> {
        let length = (end - start).length();
        if !(length > within && length.is_finite()) || corners.len() < 3 {
            return None;
        }
        let along = (end - start) / length;
        let count = corners.len();
        let at: Vec<(f64, f64)> = corners.iter().map(|corner| (along.dot(&(*corner - start)), along.cross(&(*corner - start)))).collect();
        let side = |index: usize| {
            let off = at[index % count].1;
            if off.abs() <= within { 0 } else if off > 0.0 { 1 } else { -1 }
        };
        let first = (0..count).find(|index| side(*index) != 0)?;
        let mut course = Self { corners, start, along, length, within, over: Vec::new(), back: Vec::new(), crossed: Vec::new() };
        let mut index = first;
        while index < first + count {
            // From a corner beside the line over those on it to the next beside it.
            let next = (index + 1..).find(|next| side(*next) != 0)?;
            let goes_over = side(index) != side(next);
            let on = index + 1..next;
            if on.len() >= 2 {
                let reach = on.fold([f64::INFINITY, f64::NEG_INFINITY], |[low, high], corner| {
                    let s = at[corner % count].0;
                    [low.min(s), high.max(s)]
                });
                if goes_over { course.over.push(reach) } else { course.back.push(reach) }
            } else {
                let crossing = if on.len() == 1 {
                    at[(index + 1) % count].0
                } else {
                    let (a, b) = (at[index % count], at[next % count]);
                    a.0 + (b.0 - a.0) * a.1 / (a.1 - b.1)
                };
                if goes_over {
                    course.crossed.push(crossing);
                }
            }
            index = next;
        }
        Some(course)
    }

    fn place(&self, distance: f64) -> Place {
        let point = self.start + self.along * distance;
        let mut inside = false;
        for (a, b) in self.corners.iter().zip(self.corners.iter().cycle().skip(1)) {
            let edge = *b - *a;
            let length = edge.length();
            let (s, off) = (edge.dot(&(point - *a)) / length, edge.cross(&(point - *a)) / length);
            if off.abs() <= self.within && s >= -self.within && s <= length + self.within {
                return Place::On;
            }
            if (a.y > point.y) != (b.y > point.y) && point.x < edge.x * (point.y - a.y) / edge.y + a.x {
                inside = !inside;
            }
        }
        if inside { Place::Inside } else { Place::Outside }
    }

    /// What is left of a piece that lies along an edge. Found by measuring
    /// what AutoCAD plots, not by how it gets there: where the piece passes
    /// the outline it counts from one end whether it is inside, half a step
    /// at each end of an edge the outline goes over, a whole one at a crossing.
    fn plotted(&self) -> Vec<[f64; 2]> {
        let (near, length, rises) = (self.within, self.length, rises(self.along));
        let (first, last) = (self.place(0.0), self.place(length));
        let within = |s: f64| s > near && s < length - near;
        let mut passes: Vec<(f64, u32)> = self.over.iter().flatten().filter(|s| within(**s)).map(|s| (*s, 1)).collect();
        let over_an_edge = !passes.is_empty();
        passes.extend(self.crossed.iter().filter(|s| within(**s)).map(|s| (*s, 2)));
        if passes.is_empty() {
            // An edge the outline goes over ends where the piece begins, or
            // begins where it ends: the piece goes on from it inside.
            let corner = first != Place::Outside && last != Place::Outside
                && self.over.iter().any(|[low, high]| high.abs() <= near || (low - length).abs() <= near);
            let whole = first == Place::Inside || corner || self.place(length * 0.5) == Place::Inside;
            return if whole { vec![[0.0, length]] } else { Vec::new() };
        }
        // Off the floor of a notch and out towards the smaller x, AutoCAD
        // takes the outside for the inside.
        let outside_in = !over_an_edge && last == Place::Outside && !rises
            && self.back.iter().any(|[low, high]| *low <= near && *high >= -near)
            && self.back.iter().any(|[low, high]| high.min(length) - low.max(0.0) > near);
        passes.sort_unstable_by(|a, b| if rises { a.0.total_cmp(&b.0) } else { b.0.total_cmp(&a.0) });
        let (mut from, to, begins, ends) = if rises { (0.0, length, first, last) } else { (length, 0.0, last, first) };
        let mut halves = if begins == Place::Outside { 0 } else { 2 };
        let mut parts: Vec<[f64; 2]> = Vec::new();
        let mut keep = |from: f64, to: f64, halves: u32| {
            if (halves / 2 % 2 == 1) != outside_in {
                parts.push([from.min(to), from.max(to)]);
            }
        };
        for (s, step) in passes {
            keep(from, s, halves);
            halves += step;
            from = s;
        }
        if (halves / 2 % 2 == 1) != outside_in && !outside_in && ends == Place::Outside {
            return Vec::new();
        }
        keep(from, to, halves);
        joined(parts)
    }
}
