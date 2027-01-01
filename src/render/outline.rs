//! Boundaries of planar meshes, with internal triangle edges removed.

use std::collections::HashMap;

use crate::types::{Vector2, Vector3};

use super::polygon_cut::{add_intersections, xy, PolygonCut};
use super::ClipSense;

type Key = [i64; 2];

struct Edges {
    points: HashMap<Key, Vector3>,
    edges: HashMap<(Key, Key), usize>,
    unit: f64,
}

impl Edges {
    fn new(points: impl Iterator<Item = Vector3>) -> Self {
        let coordinate = points.fold(1.0_f64, |max, p| max.max(p.x.abs()).max(p.y.abs()));
        Self { points: HashMap::new(), edges: HashMap::new(), unit: coordinate * (16.0 * f64::EPSILON) }
    }

    fn key(&self, point: Vector3) -> Key {
        [(point.x / self.unit).round() as i64, (point.y / self.unit).round() as i64]
    }

    fn add(&mut self, a: Vector3, b: Vector3) {
        let (from, to) = (self.key(a), self.key(b));
        if from == to {
            return;
        }
        if let Some(reverse) = self.edges.get_mut(&(to, from)) {
            *reverse -= 1;
            if *reverse == 0 {
                self.edges.remove(&(to, from));
            }
        } else {
            self.points.entry(from).or_insert(a);
            self.points.entry(to).or_insert(b);
            *self.edges.entry((from, to)).or_default() += 1;
        }
    }

    fn rings(self) -> Vec<Vec<Vector3>> {
        let mut sorted: Vec<_> = self.edges.into_keys().collect();
        sorted.sort_unstable_by(|a, b| b.cmp(a));
        let mut next: HashMap<Key, Vec<Key>> = HashMap::new();
        for &(from, to) in &sorted {
            next.entry(from).or_default().push(to);
        }
        let mut rings = Vec::new();
        for (first, _) in sorted.into_iter().rev() {
            while let Some(second) = next.get_mut(&first).and_then(Vec::pop) {
                let mut keys = vec![first];
                let mut current = second;
                while current != first {
                    keys.push(current);
                    let Some(following) = next.get_mut(&current).and_then(Vec::pop) else { break; };
                    current = following;
                }
                if current == first && keys.len() >= 3 {
                    rings.push(keys.into_iter().map(|key| self.points[&key]).collect());
                }
            }
        }
        rings
    }
}

/// The primitive's source mesh must be an uncut planar tessellation.
pub(super) fn mesh_rings(triangles: &[Vector3]) -> Vec<Vec<Vector3>> {
    let mut edges = Edges::new(triangles.iter().copied());
    for &[a, b, c] in triangles.as_chunks::<3>().0 {
        let orientation = (b - a).cross(&(c - a)).z;
        if orientation > 0.0 {
            for (start, end) in [(a, b), (b, c), (c, a)] {
                edges.add(start, end);
            }
        } else if orientation < 0.0 {
            for (start, end) in [(a, c), (c, b), (b, a)] {
                edges.add(start, end);
            }
        }
    }
    edges.rings()
}

fn ring_edges(ring: &[Vector3]) -> impl Iterator<Item = (Vector3, Vector3)> + '_ {
    ring.iter().copied().zip(ring.iter().copied().cycle().skip(1))
}

fn winding(rings: &[Vec<Vector3>], point: Vector2) -> i32 {
    let mut count = 0;
    for (a, b) in rings.iter().flat_map(|ring| ring_edges(ring)) {
        let cross = (b.x - a.x) * (point.y - a.y) - (b.y - a.y) * (point.x - a.x);
        if a.y <= point.y && point.y < b.y && cross > 0.0 {
            count += 1;
        } else if b.y <= point.y && point.y < a.y && cross < 0.0 {
            count -= 1;
        }
    }
    count
}

/// Clip an oriented set of rings against one logical boundary. Retained
/// subject edges and the exposed pieces of the clip ring form the output.
pub(super) fn cut_rings(rings: &[Vec<Vector3>], clip: &PolygonCut<'_>) -> Vec<Vec<Vector3>> {
    let Some(first) = rings.first().and_then(|ring| ring.first()) else { return Vec::new(); };
    let mut normal = Vector3::ZERO;
    for (a, b) in ring_edges(&rings[0]) {
        normal = normal + (a - *first).cross(&(b - *first));
    }
    if normal.z == 0.0 {
        return Vec::new();
    }
    let lift = |point: Vector2| Vector3::new(point.x, point.y, first.z
        - ((point.x - first.x) * normal.x + (point.y - first.y) * normal.y) / normal.z);
    let mut edges = Edges::new(rings.iter().flatten().copied().chain(clip.ring.iter().copied().map(lift)));
    let mut stops = Vec::new();
    for (a, b) in rings.iter().flat_map(|ring| ring_edges(ring)) {
        clip.segments(a, b, &mut stops, |a, b| edges.add(a, b));
    }
    let boundary = clip.ring.iter().copied().zip(clip.ring.iter().copied().cycle().skip(1));
    let area: f64 = boundary.clone().map(|(a, b)| a.x * b.y - b.x * a.y).sum();
    let forward = (area > 0.0) == (clip.sense == ClipSense::KeepInside);
    for (a, b) in boundary {
        let (a, b) = if forward { (a, b) } else { (b, a) };
        stops.clear();
        stops.extend([0.0, 1.0]);
        for (p, q) in rings.iter().flat_map(|ring| ring_edges(ring)) {
            add_intersections(a, b, xy(p), xy(q), &mut stops);
        }
        stops.sort_unstable_by(f64::total_cmp);
        stops.dedup_by(|a, b| (*a - *b).abs() <= 1e-12);
        for t in stops.windows(2) {
            if winding(rings, a + (b - a) * ((t[0] + t[1]) * 0.5)) != 0 {
                edges.add(lift(a + (b - a) * t[0]), lift(a + (b - a) * t[1]));
            }
        }
    }
    edges.rings()
}
