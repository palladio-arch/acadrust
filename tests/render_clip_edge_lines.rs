//! A plotted line that runs exactly along the edge of a clip: it stays at a
//! block clipped by a rectangle stored as two corners, and goes at a clip
//! stored as a polygon, at an inverted one and at a viewport.
#![cfg(feature = "render")]

use acadrust::entities::{Arc, EntityType, Insert, Line, LwPolyline, Viewport};
use acadrust::objects::{Dictionary, ObjectType, SpatialFilter};
use acadrust::render::{
    clip_corners, clip_edge_line, clip_hole, compile, compile_with, place_point, place_within, ClipCorners, ClipEdgeLine, ClipKind, CompileOptions,
    DisplaySpace, Scene, SheetOptions,
};
use acadrust::tables::BlockRecord;
use acadrust::types::{Handle, Matrix4, Transform, Vector2, Vector3};
use acadrust::CadDocument;

const LOW: (f64, f64) = (3.0, 2.0);
const HIGH: (f64, f64) = (12.0, 7.5);

fn point((x, y): (f64, f64)) -> Vector2 {
    Vector2::new(x, y)
}

/// Of a line in the clipped block itself.
fn cut_line(clip: &ClipCorners, start: Vector2, end: Vector2) -> ClipEdgeLine {
    let [start, end] = [start, end].map(|p| Vector3::new(p.x, p.y, 0.0));
    clip_edge_line(clip, &Transform::identity(), start, end)
}

/// In a drawing that is its own scene.
fn edge_line(corners: &[Vector2], start: Vector2, end: Vector2) -> ClipEdgeLine {
    cut_line(&ClipCorners::new(ClipKind::Polygon, corners.to_vec()), start, end)
}

fn corners() -> Vec<Vector2> {
    [LOW, (HIGH.0, LOW.1), HIGH, (LOW.0, HIGH.1)].map(point).to_vec()
}

fn block(doc: &mut CadDocument, name: &str) -> Handle {
    let mut record = BlockRecord::new(name);
    record.handle = doc.allocate_handle();
    let handle = record.handle;
    doc.block_records.add(record).unwrap();
    handle
}

fn line(doc: &mut CadDocument, owner: Option<Handle>, from: (f64, f64), to: (f64, f64)) -> Handle {
    let mut line = Line::from_coords(from.0, from.1, 0.0, to.0, to.1, 0.0);
    if let Some(owner) = owner {
        line.common.owner_handle = owner;
    }
    doc.add_entity(EntityType::Line(line)).unwrap()
}

/// Clips `insert` by `boundary`, in the coordinates of its block.
fn clip(doc: &mut CadDocument, insert: Handle, boundary: Vec<Vector2>, inverted: bool) {
    let extension = doc.ensure_extension_dictionary(insert);
    let mut dictionary = Dictionary::new();
    dictionary.handle = doc.allocate_handle();
    dictionary.owner = extension;
    let mut filter = SpatialFilter::new();
    filter.handle = doc.allocate_handle();
    filter.owner = dictionary.handle;
    let handle = filter.handle;
    filter.boundary_points = if inverted {
        // What stays: a wide frame, with a slit to the hole.
        [(3.0, 7.5), (3.0, 2.0), (12.0, 2.0), (12.0, 7.5), (3.00001, 7.5), (3.00001, 40.0),
            (60.0, 40.0), (60.0, -40.0), (-40.0, -40.0), (-40.0, 40.0), (3.0, 40.0)].map(point).to_vec()
    } else {
        boundary.clone()
    };
    dictionary.add_entry("SPATIAL", handle);
    let Some(ObjectType::Dictionary(extension)) = doc.objects.get_mut(&extension) else { panic!("insert extension"); };
    extension.add_entry("ACAD_FILTER", dictionary.handle);
    doc.objects.insert(handle, ObjectType::SpatialFilter(Box::new(filter)));
    doc.objects.insert(dictionary.handle, ObjectType::Dictionary(dictionary));
    if inverted {
        doc.set_inverted_clip(handle, &boundary).unwrap();
    }
}

/// Parts of the four edges, walked both ways, then lines just inside and just
/// outside of the upper one.
const ON_EDGE: [((f64, f64), (f64, f64)); 8] = [
    ((4.0, 2.0), (6.0, 2.0)), ((10.0, 2.0), (8.0, 2.0)), ((12.0, 3.0), (12.0, 4.0)), ((12.0, 7.0), (12.0, 5.5)),
    ((11.0, 7.5), (9.0, 7.5)), ((4.5, 7.5), (7.0, 7.5)), ((3.0, 6.0), (3.0, 5.0)), ((3.0, 2.5), (3.0, 4.0)),
];
const BESIDE: [((f64, f64), (f64, f64)); 2] = [((5.0, 7.49), (6.0, 7.49)), ((5.0, 7.51), (6.0, 7.51))];

fn plot(doc: &CadDocument, space: DisplaySpace) -> [Scene; 2] {
    let options = CompileOptions { space, skip_non_plot_layers: true, ..Default::default() };
    [compile_with(doc, &options, &SheetOptions::default()).unwrap().scene, compile(doc, &options)]
}

fn length(scene: &Scene, handle: Handle) -> f64 {
    scene.strokes.iter().filter(|stroke| stroke.source.handle == handle)
        .flat_map(|stroke| stroke.points.windows(2)).map(|pair| (pair[1] - pair[0]).length()).sum()
}

/// Whether each line is drawn: whole or not at all.
fn shown(scene: &Scene, lines: &[Handle], drawn: &[((f64, f64), (f64, f64))]) -> Vec<bool> {
    lines.iter().zip(drawn).map(|(handle, (from, to))| {
        let (length, whole) = (length(scene, *handle), (point(*to) - point(*from)).length());
        assert!(length < 1e-6 || (length - whole).abs() < 1e-6, "{from:?} to {to:?} is cut to {length}");
        length > 1e-6
    }).collect()
}

#[test]
fn a_line_along_the_edge_of_a_block_clip_stays_only_at_two_corners() {
    let two = || vec![point(LOW), point(HIGH)];
    let drawn: Vec<_> = ON_EDGE.into_iter().chain(BESIDE).collect();
    // The clips from the block outwards, each with whether it is inverted.
    for (name, clips, stays) in [
        ("two corners", vec![(two(), false)], true),
        ("the same rectangle as a polygon", vec![(corners(), false)], false),
        ("two corners, inverted", vec![(two(), true)], false),
        ("a polygon, inverted", vec![(corners(), true)], false),
        ("two corners twice", vec![(two(), false), (two(), false)], true),
        ("two corners in a polygon", vec![(two(), false), (corners(), false)], false),
        ("a polygon in two corners", vec![(corners(), false), (two(), false)], false),
    ] {
        for (rotation, at) in [(0.0, Vector3::ZERO), (0.45, Vector3::new(1830.5, 6612.25, 0.0))] {
            let mut doc = CadDocument::new();
            let mut owner = block(&mut doc, "PART");
            let lines: Vec<_> = drawn.iter().map(|(from, to)| line(&mut doc, Some(owner), *from, *to)).collect();
            let mut content = "PART".to_owned();
            let depth = clips.len();
            let inside_out = clips.iter().any(|(_, inverted)| *inverted);
            for (level, (boundary, inverted)) in clips.clone().into_iter().enumerate() {
                let mut insert = Insert::new(content.as_str(), Vector3::ZERO);
                if level + 1 == depth {
                    insert.rotation = rotation;
                    insert.insert_point = at;
                } else {
                    content = format!("LEVEL{level}");
                    owner = block(&mut doc, &content);
                    insert.common.owner_handle = owner;
                }
                let insert = doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
                clip(&mut doc, insert, boundary, inverted);
            }
            let [sheet, _] = plot(&doc, DisplaySpace::Model);
            let expected: Vec<_> = [stays; 8].into_iter().chain([!inside_out, inside_out]).collect();
            assert_eq!(shown(&sheet, &lines, &drawn), expected, "{name}, turned {rotation}");
        }
    }
}

/// Far from the origin two numbers that follow one another lie further apart
/// than any rounding near it.
#[test]
fn far_from_the_origin_a_line_along_the_edge_is_still_on_it() {
    let drawn: Vec<_> = ON_EDGE.into_iter().chain([((5.0, 7.48), (6.0, 7.48)), ((5.0, 7.52), (6.0, 7.52))]).collect();
    for (place, scale) in [(0.0, None), (1.8e8, None), (1.8e8, Some(1.0)), (1.8e8, Some(0.2)), (6.6e8, Some(0.1))] {
        for (boundary, stays) in [(vec![point(HIGH), point(LOW)], true), (corners().into_iter().rev().collect(), false)] {
            for step in 0..20 {
                let (at, angle) = (Vector3::new(place + 0.37 * f64::from(step), place / 1.7 - 1.13, 0.0), 0.31 * f64::from(step));
                let mut doc = CadDocument::new();
                let owner = block(&mut doc, "PART");
                let lines: Vec<_> = drawn.iter().map(|(from, to)| line(&mut doc, Some(owner), *from, *to)).collect();
                let mut insert = Insert::new("PART", at).with_scale(-1.0, 1.0, 1.0);
                insert.rotation = angle;
                let insert = doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
                clip(&mut doc, insert, boundary.clone(), false);
                // As stored by a program: both matrices start in the drawing.
                let placed = Matrix4::translation(at.x, at.y, 0.0) * Matrix4::rotation_z(angle) * Matrix4::scaling(-1.0, 1.0, 1.0);
                let back = Matrix4::scaling(-1.0, 1.0, 1.0) * Matrix4::rotation_z(-angle) * Matrix4::translation(-at.x, -at.y, 0.0);
                for object in doc.objects.values_mut() {
                    if let ObjectType::SpatialFilter(filter) = object {
                        (filter.inverse_block_transform, filter.clip_bound_transform) = (back, back);
                    }
                }
                let space = if let Some(scale) = scale {
                    let middle = placed.transform_point(Vector3::new(7.5, 4.75, 0.0));
                    let mut view = Viewport::new();
                    view.id = 2;
                    (view.width, view.height) = (40.0, 40.0);
                    view.view_height = 40.0 / scale;
                    view.view_center = middle;
                    view.view_direction = Vector3::UNIT_Z;
                    doc.add_entity_to_layout(EntityType::Viewport(Box::new(view)), "Layout1").unwrap();
                    DisplaySpace::Layout("Layout1".into())
                } else {
                    DisplaySpace::Model
                };
                for scene in plot(&doc, space) {
                    let shown: Vec<_> = lines.iter().map(|handle| length(&scene, *handle) / scale.unwrap_or(1.0)).collect();
                    let whole = drawn.iter().enumerate().map(|(index, (from, to))| {
                        let drawn = if index < 8 { stays } else { index == 8 };
                        if drawn { (point(*to) - point(*from)).length() } else { 0.0 }
                    });
                    for (index, (length, whole)) in shown.iter().zip(whole).enumerate() {
                        assert!((length - whole).abs() < 1e-4, "{place:e}, {scale:?}, two corners {stays}, step {step}, line {index}: {length} of {whole}");
                    }
                }
            }
        }
    }
}

#[test]
fn a_line_along_a_slanted_edge_goes() {
    let mut doc = CadDocument::new();
    let owner = block(&mut doc, "PART");
    let drawn = [((11.0, 6.0), (10.0, 7.0)), ((9.5, 7.5), (10.25, 6.75)), ((10.99, 5.99), (9.99, 6.99))];
    let lines = drawn.map(|(from, to)| line(&mut doc, Some(owner), from, to));
    let insert = doc.add_entity(EntityType::Insert(Box::new(Insert::new("PART", Vector3::ZERO)))).unwrap();
    clip(&mut doc, insert, [LOW, (12.0, 2.0), (12.0, 5.0), (9.5, 7.5), (3.0, 7.5)].map(point).to_vec(), false);
    for scene in plot(&doc, DisplaySpace::Model) {
        assert_eq!(shown(&scene, &lines, &drawn), [false, false, true]);
    }
}

/// What is plotted of a piece that lies along edges of a clip polygon, by
/// where it begins, its middle lies and it ends, and by its direction.
#[test]
fn a_piece_along_the_edges_of_a_clip_polygon() {
    // A step in the outline at (10, 5), and a slot with its floor from 13 to
    // 24. All pieces run at y = 5.
    let step: &[(f64, f64)] = &[(0.0, 0.0), (30.0, 0.0), (30.0, 9.0), (10.0, 9.0), (10.0, 5.0), (0.0, 5.0)];
    let slot: &[(f64, f64)] = &[(0.0, 0.0), (33.0, 0.0), (33.0, 12.0), (24.0, 12.0), (24.0, 5.0), (13.0, 5.0), (13.0, 12.0), (0.0, 12.0)];
    let all = |from: f64, to: f64| vec![[0.0, (to - from).abs()]];
    let cases = [
        // On one edge.
        (step, 1.0, 9.0, vec![]),
        (slot, 15.0, 20.0, vec![]),
        // From inside to inside, or onto an edge.
        (slot, 10.0, 25.0, all(10.0, 25.0)),
        (slot, 29.0, 15.0, all(29.0, 15.0)),
        // From an edge to inside, the middle inside.
        (step, 3.0, 28.0, all(3.0, 28.0)),
        (slot, 18.0, 32.0, all(18.0, 32.0)),
        // The middle on the edge: the outline goes on to the other side, or comes back.
        (step, 3.0, 15.0, all(3.0, 15.0)),
        (slot, 15.0, 29.0, vec![]),
        // From outside over the edge of the step, and out over it.
        (step, -4.0, 26.0, vec![[14.0, 30.0]]),
        (step, 26.0, -4.0, vec![[0.0, 16.0]]),
        // Off the floor of the slot and out towards the smaller x: the outside alone.
        (slot, 20.0, -5.0, vec![[20.0, 25.0]]),
        (slot, 15.0, 40.0, vec![[0.0, 18.0]]),
    ];
    for (corners, from, to, expected) in cases {
        for upright in [false, true] {
            for reversed in [false, true] {
                let place = |x: f64, y: f64| if upright { Vector2::new(700.0 + y, 300.0 + x) } else { Vector2::new(700.0 + x, 300.0 + y) };
                let mut ring: Vec<_> = corners.iter().map(|&(x, y)| place(x, y)).collect();
                if reversed {
                    ring.reverse();
                }
                let line = edge_line(&ring, place(from, 5.0), place(to, 5.0));
                assert_eq!(line.plotted, expected, "{from} to {to}, upright: {upright}");
                assert!(line.along_edge && !line.uncertain && !line.ends_at_corner && !line.through_corner);
            }
        }
    }
    // With an end at a corner: along the whole edge nothing; on from the edge
    // all, over the floor that its middle lies on.
    let bays = [(0.0, 0.0), (30.0, 0.0), (30.0, 9.0), (21.0, 9.0), (21.0, 5.0), (17.0, 5.0), (17.0, 9.0), (8.0, 9.0), (8.0, 5.0), (0.0, 5.0)].map(point);
    for (from, to, expected) in [
        (0.0, 8.0, vec![]), (8.0, 0.0, vec![]), (2.0, 8.0, vec![]),
        (8.0, 29.0, all(8.0, 29.0)), (29.0, 8.0, all(29.0, 8.0)),
    ] {
        let line = edge_line(&bays, point((from, 5.0)), point((to, 5.0)));
        assert!(line.ends_at_corner);
        assert_eq!(line.plotted, expected, "{from} to {to}");
    }
    // With the outside towards the larger x the edge of the step stays.
    let mirrored: Vec<_> = step.iter().map(|&(x, y)| Vector2::new(-x, y)).collect();
    let line = edge_line(&mirrored, Vector2::new(4.0, 5.0), Vector2::new(-26.0, 5.0));
    assert_eq!(line.plotted, [[4.0, 30.0]]);

    let ring: Vec<_> = step.iter().copied().map(point).collect();
    assert!(edge_line(&ring, point((10.0, 5.0)), point((25.0, 5.0))).ends_at_corner);
    assert!(edge_line(&ring, point((8.0, 3.0)), point((13.0, 8.0))).through_corner);
    // On no edge: the part within the clip.
    let apart = edge_line(&ring, point((-3.0, 3.0)), point((13.0, 3.0)));
    assert!(!apart.along_edge && !apart.uncertain && !apart.through_corner && !apart.ends_at_corner);
    assert_eq!(apart.plotted, [[3.0, 16.0]]);
}

/// Just beside an edge it matters which way the edge looks, how long the line
/// is and where it begins; the same to either side.
#[test]
fn what_is_left_just_beside_an_edge_of_a_clip_polygon() {
    let ring = [(0.0, 0.0), (30.0, 0.0), (30.0, 9.0), (10.0, 9.0), (10.0, 5.0), (0.0, 5.0)];
    for unit in [1.0, 0.02] {
        for (turn, looks_up) in [(1.0, true), (-1.0, false)] {
            let place = |x: f64, y: f64| Vector2::new(turn * x, turn * y);
            let mut filter = SpatialFilter::new();
            filter.boundary_points = ring.map(|(x, y)| Vector2::new(turn * x, turn * y)).to_vec();
            let clip = clip_corners(&filter, &Transform::from_scaling(Vector3::new(unit, unit, unit))).unwrap();
            let left = |from: f64, to: f64, off: f64| {
                let line = cut_line(&clip, place(from, 5.0 + off), place(to, 5.0 + off));
                assert!(line.along_edge && !line.uncertain, "{from} to {to}, {off:e} off, unit {unit}");
                (line.plotted.iter().map(|[low, high]| high - low).sum::<f64>() / unit).round()
            };
            for off in [0.0, 9e-11, -9e-11] {
                assert_eq!([left(2.0, 8.0, off), left(2.0, 26.0, off), left(26.0, 2.0, off)], [0.0, 24.0, 24.0], "{off:e} off");
            }
            for off in [5e-10, -5e-10, 1e-8, -1e-8] {
                let whole = |length: f64| if looks_up { length } else { 0.0 };
                assert_eq!([left(2.0, 8.0, off), left(2.0, 26.0, off), left(26.0, 2.0, off)], [whole(6.0), whole(24.0), 24.0], "{off:e} off");
            }
            let limit = cut_line(&clip, place(2.0, 5.0 + 1.001e-10), place(8.0, 5.0 + 1.001e-10));
            assert!(limit.uncertain || !looks_up);
        }
    }
    // A long line goes by where it lies from a thousandth of that on.
    let large = ring.map(|(x, y)| Vector2::new(1000.0 * x, 1000.0 * y)).to_vec();
    for (off, whole) in [(5e-9, false), (-5e-9, true)] {
        let line = edge_line(&large, Vector2::new(2000.0, 5000.0 + off), Vector2::new(8000.0, 5000.0 + off));
        assert_eq!(!line.plotted.is_empty(), whole, "{off:e} off");
    }
}

/// Just beside an outer side a line stays only at the right one, and there on
/// the inside. A corner in the middle of a side leaves everything along it open.
#[test]
fn what_is_left_just_beside_the_outer_sides_of_a_clip_polygon() {
    for off in [2e-10, 6e-9] {
        for (from, to, out, inside) in [
            ((5.0, 7.5), (9.0, 7.5), (0.0, 1.0), false), ((9.0, 2.0), (5.0, 2.0), (0.0, -1.0), false),
            ((3.0, 3.0), (3.0, 6.0), (-1.0, 0.0), false), ((12.0, 6.0), (12.0, 3.0), (1.0, 0.0), true),
        ] {
            for (side, left) in [(off, false), (-off, inside)] {
                let at = |(x, y): (f64, f64)| Vector2::new(x + side * out.0, y + side * out.1);
                let line = edge_line(&corners(), at(from), at(to));
                assert!(line.along_edge && !line.uncertain);
                assert_eq!(!line.plotted.is_empty(), left, "{from:?} to {to:?}, {side:e} off");
            }
        }
    }
    let mut straight = corners();
    straight.insert(3, point((8.0, 7.5)));
    for (from, to) in [((4.0, 7.5), (7.0, 7.5)), ((4.0, 7.5), (20.0, 7.5)), ((4.0, 7.5 - 1e-9), (7.0, 7.5 - 1e-9))] {
        assert!(edge_line(&straight, point(from), point(to)).uncertain);
    }
    assert!(!edge_line(&straight, point((4.0, 2.0)), point((7.0, 2.0))).uncertain);
}

/// At places that do not round well, shown small, a line exactly on an edge is
/// on it: at two corners it stays, at a polygon it goes, and it is certain.
#[test]
fn a_line_exactly_on_an_edge_is_certain_at_any_scale() {
    let mut seed = 20_481_u64;
    let mut next = |least: f64, most: f64| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        least + (most - least) * ((seed >> 20) as f64 / (1_u64 << 44) as f64)
    };
    for scale in [0.02, 0.002] {
        for _ in 0..1250 {
            let (x, y) = (next(-9e4, 9e4), next(-9e4, 9e4));
            let (right, top) = (x + next(500.0, 9000.0), y + next(500.0, 9000.0));
            let to_scene = Transform::from_matrix(
                Matrix4::translation(next(0.0, 900.0) - scale * x, next(0.0, 600.0) - scale * y, 0.0) * Matrix4::scaling(scale, scale, scale),
            );
            let mut filter = SpatialFilter::new();
            for two in [true, false] {
                filter.boundary_points = if two { vec![Vector2::new(x, y), Vector2::new(right, top)] } else {
                    vec![Vector2::new(x, y), Vector2::new(right, y), Vector2::new(right, top), Vector2::new(x, top)]
                };
                let clip = clip_corners(&filter, &to_scene).unwrap();
                let (along, up) = (next(0.1, 0.4), next(0.6, 0.9));
                let [from, to] = [along, up].map(|at| Vector2::new(x + at * (right - x), y + at * (top - y)));
                for (start, end, out) in [
                    (Vector2::new(from.x, top), Vector2::new(to.x, top), Vector2::new(0.0, 1.0)),
                    (Vector2::new(to.x, y), Vector2::new(from.x, y), Vector2::new(0.0, -1.0)),
                    (Vector2::new(x, from.y), Vector2::new(x, to.y), Vector2::new(-1.0, 0.0)),
                    (Vector2::new(right, to.y), Vector2::new(right, from.y), Vector2::new(1.0, 0.0)),
                ] {
                    let line = cut_line(&clip, start, end);
                    assert!(line.along_edge && !line.uncertain, "{start:?} to {end:?}, scale {scale}");
                    assert_eq!(line.plotted.len(), usize::from(two), "{start:?} to {end:?}, scale {scale}");
                    if two {
                        assert!(cut_line(&clip, start + out * 6e-11, end + out * 6e-11).plotted.is_empty());
                    }
                }
            }
        }
    }
}

/// The renderer goes by the numbers of the drawing too, also for a line in a
/// block inside the clipped one, and for a dash.
#[test]
fn a_line_on_an_edge_of_two_corners_stays_in_a_small_drawing() {
    for step in 0..40 {
        let (x, y) = (12_345.1 + 17.37 * f64::from(step), 6_789.3 - 3.91 * f64::from(step));
        let (wide, high) = (420.7, 233.9);
        let mut doc = CadDocument::new();
        let owner = block(&mut doc, "PART");
        let inner = block(&mut doc, "INNER");
        let (right, top) = (x + wide, y + high);
        let lines = [((x + 20.3, top), (x + 90.9, top)), ((x + 20.3, y), (x + 90.9, y)), ((right, y + 7.7), (right, y + 88.1)), ((x, y + 7.7), (x, y + 88.1))]
            .map(|(from, to)| line(&mut doc, Some(owner), from, to));
        let outside = line(&mut doc, Some(owner), (x + 20.3, top + 2e-11), (x + 90.9, top + 2e-11));
        let crossing = line(&mut doc, Some(owner), (x + 30.3, top + 50.0), (x + 30.3, top));
        let deep = line(&mut doc, Some(inner), (0.0, 0.0), (50.0, 0.0));
        let mut nested = Insert::new("INNER", Vector3::new(x + 100.0, top, 0.0));
        nested.common.owner_handle = owner;
        doc.add_entity(EntityType::Insert(Box::new(nested))).unwrap();
        let mut insert = Insert::new("PART", Vector3::new(77.3 - 0.02 * x, 41.9 - 0.02 * y, 0.0));
        insert.set_scale_unchecked(0.02, 0.02, 0.02);
        let insert = doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
        clip(&mut doc, insert, vec![Vector2::new(x, y), Vector2::new(right, top)], false);
        let scene = &plot(&doc, DisplaySpace::Model)[0];
        assert!(lines.iter().chain([&deep]).all(|line| length(scene, *line) > 0.9), "step {step}");
        assert!([outside, crossing].iter().all(|line| !scene.strokes.iter().any(|stroke| stroke.source.handle == *line)), "step {step}");
    }
}

/// A clip stands at any scale of its insert, and a line on its edge is on it.
#[test]
fn a_clip_stands_at_any_scale_of_its_insert() {
    for scale in [2000.0, 5000.0, 1e7, 0.0002] {
        let mut doc = CadDocument::new();
        let owner = block(&mut doc, "PART");
        let over = line(&mut doc, Some(owner), (1.0, 4.0), (20.0, 4.0));
        let edge = line(&mut doc, Some(owner), (5.0, HIGH.1), (9.0, HIGH.1));
        let mut insert = Insert::new("PART", Vector3::ZERO);
        insert.set_scale_unchecked(scale, scale, scale);
        let insert = doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
        clip(&mut doc, insert, corners().iter().map(|p| *p * scale).collect(), false);
        for object in doc.objects.values_mut() {
            if let ObjectType::SpatialFilter(filter) = object {
                filter.inverse_block_transform = Matrix4::scaling(1.0 / scale, 1.0 / scale, 1.0 / scale);
            }
        }
        for scene in plot(&doc, DisplaySpace::Model) {
            assert!((length(&scene, over) / scale - 9.0).abs() < 1e-6, "scale {scale}: {}", length(&scene, over) / scale);
            assert_eq!(length(&scene, edge), 0.0, "scale {scale}");
        }
    }
}

/// Where a program asks for the scene alone, a clip turned inside out cuts by
/// the frame as it is stored, and a wall along the hole loses its part there.
/// By the hole itself the wall stays whole, as its one end lies apart.
#[test]
fn a_wall_past_an_inverted_clip_keeps_its_part_outside() {
    let mut doc = CadDocument::new();
    let owner = block(&mut doc, "PART");
    let over = line(&mut doc, Some(owner), (5.0, 7.5), (20.0, 7.5));
    let insert = doc.add_entity(EntityType::Insert(Box::new(Insert::new("PART", Vector3::ZERO)))).unwrap();
    clip(&mut doc, insert, corners(), true);
    for (scene, left) in plot(&doc, DisplaySpace::Model).iter().zip([15.0, 8.0]) {
        assert!((length(scene, over) - left).abs() < 1e-4, "{}", length(scene, over));
    }
}

/// A clip of two corners is exact: on its edge and inside all stays, outside
/// nothing. Turned inside out it is the rest, without what lies on the edge.
#[test]
fn a_clip_of_two_corners_is_exact() {
    let mut filter = SpatialFilter::new();
    filter.boundary_points = vec![point(LOW), point(HIGH)];
    let to_scene = Transform::from_scaling(Vector3::new(0.02, 0.02, 0.02));
    let clip = clip_corners(&filter, &to_scene).unwrap();
    let hole = clip_hole(&filter, &filter.boundary_points, &to_scene).unwrap();
    for (from, to, off, left) in [
        (5.0, 9.0, 0.0, 4.0), (5.0, 9.0, -1e-11, 4.0), (5.0, 9.0, 1e-11, 0.0), (5.0, 9.0, 2e-12, 4.0), (5.0, 9.0, 1e-9, 0.0),
        (-1.0, 20.0, 0.0, 9.0), (20.0, -1.0, -1e-9, 9.0), (-1.0, 20.0, 1e-9, 0.0),
    ] {
        let [start, end] = [from, to].map(|x| Vector2::new(x, HIGH.1 + off));
        for (clip, left) in [(&clip, left), (&hole, if to - from == 4.0 && (0.0..5e-12).contains(&off) { 0.0 } else { f64::abs(to - from) - left })] {
            let line = cut_line(clip, start, end);
            let plotted: f64 = line.plotted.iter().map(|[low, high]| (high - low) / 0.02).sum();
            assert!(!line.uncertain && (plotted - left).abs() < 1e-6, "{:?}, {from} to {to}, {off:e} off: {plotted}", clip.kind);
        }
    }
}

/// A polygon turned inside out leaves the rest, but for a line on a side and
/// one beside it from corner to corner, which neither leaves.
#[test]
fn a_clip_polygon_turned_inside_out_leaves_the_rest() {
    let ring = [(0.0, 0.0), (-30.0, 0.0), (-30.0, -9.0), (-10.0, -9.0), (-10.0, -5.0), (0.0, -5.0)].map(point).to_vec();
    let hole = ClipCorners::new(ClipKind::InsideOut, ring);
    for (from, to, off, left) in [
        (-2.0, -8.0, 0.0, 0.0), (-2.0, -26.0, 0.0, 0.0), (-2.0, -8.0, 1e-9, 6.0), (-26.0, -2.0, 1e-9, 0.0),
        (-2.0, -26.0, 1e-9, 24.0), (-2.0, -8.0, 1e-3, 0.0), (-2.0, -8.0, -1e-3, 6.0),
    ] {
        let line = cut_line(&hole, Vector2::new(from, -5.0 + off), Vector2::new(to, -5.0 + off));
        let plotted: f64 = line.plotted.iter().map(|[low, high]| high - low).sum();
        assert!(!line.uncertain && (plotted - left).abs() < 1e-6, "{from} to {to}, {off:e} off: {plotted}");
    }
    let hole = ClipCorners::new(ClipKind::InsideOut, corners());
    let beside = HIGH.1 - 1e-9;
    assert!(cut_line(&hole, point((LOW.0, beside)), point((HIGH.0, beside))).plotted.is_empty());
}

/// An arc and a slanted line that leave a clip exactly through a corner of it.
#[test]
fn what_goes_through_a_corner_is_cut_there() {
    for (x, y) in [(0.0, 0.0), (12_345.1, 6_789.3), (-781.37, 90_412.9), (3.3e7, 1.7e6)] {
        for step in 0..24 {
            let mut doc = CadDocument::new();
            let owner = block(&mut doc, "PART");
            let (wide, high) = (9.0 + 0.37 * f64::from(step), 5.5 + 0.11 * f64::from(step));
            let corner = (x + wide, y + high);
            let slanted = line(&mut doc, Some(owner), (corner.0 - 3.0, corner.1 - 1.7), (corner.0 + 3.0, corner.1 + 1.7));
            // A quarter from the left side of its centre up to its top; the corner is halfway.
            let radius = 2.0;
            let half = radius * std::f64::consts::FRAC_1_SQRT_2;
            let mut arc = Arc::from_center_radius_angles(
                Vector3::new(corner.0 + half, corner.1 - half, 0.0), radius, std::f64::consts::FRAC_PI_2, std::f64::consts::PI,
            );
            arc.common.owner_handle = owner;
            let arc = doc.add_entity(EntityType::Arc(arc)).unwrap();
            let insert = doc.add_entity(EntityType::Insert(Box::new(Insert::new("PART", Vector3::ZERO)))).unwrap();
            let ring = [(x, y), (corner.0, y), corner, (x, corner.1)].map(point).to_vec();
            clip(&mut doc, insert, ring, false);
            let scene = &plot(&doc, DisplaySpace::Model)[0];
            let whole = 3.0_f64.hypot(1.7);
            assert!((length(scene, slanted) - whole).abs() < 1e-5, "at {x}, {y}, step {step}: {}", length(scene, slanted));
            let left = length(scene, arc);
            assert!(left < 1e-4 || (left - radius * std::f64::consts::FRAC_PI_4).abs() < 1e-2, "at {x}, {y}, step {step}: {left}");
        }
    }
}

/// Half a million units from the origin and shown small, what is left of a line
/// on an edge or a billionth of a unit beside it is the same as at the origin.
#[test]
fn a_line_beside_an_edge_far_from_the_origin() {
    let far = (523_417.0, 687_204.0);
    let at = |(x, y): (f64, f64)| (far.0 + x, far.1 + y);
    // An upright edge, a level one and one that slants by three to four.
    let ring = [(0.0, 0.0), (40.0, 0.0), (40.0, 30.0), (24.0, 30.0), (0.0, 12.0)];
    for (turned, scale) in [(0.0, 1.0), (0.0, 0.02), (0.7, 0.02), (std::f64::consts::FRAC_PI_2, 0.002)] {
        for off in [0.0, 1e-9, -1e-9] {
            let mut doc = CadDocument::new();
            let owner = block(&mut doc, "PART");
            let pieces = [
                ((off, 2.0), (off, 9.0)), ((3.0, off), (17.0, off)),
                ((4.0, 15.0 + off), (16.0, 24.0 + off)), ((6.0, 16.5 + off), (6.5, 16.875 + off)),
            ];
            let lines = pieces.map(|(from, to)| line(&mut doc, Some(owner), at(from), at(to)));
            let (sin, cos) = f64::sin_cos(turned);
            let mut insert = Insert::new("PART", Vector3::new(
                150.0 - scale * (far.0 * cos - far.1 * sin), 90.0 - scale * (far.0 * sin + far.1 * cos), 0.0,
            ));
            insert.set_scale_unchecked(scale, scale, scale);
            insert.rotation = turned;
            let to_scene = insert.get_transform();
            let insert = doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
            clip(&mut doc, insert, ring.map(at).map(point).to_vec(), false);
            let Some(filter) = doc.objects.values().find_map(|object| if let ObjectType::SpatialFilter(filter) = object { Some(filter) } else { None }) else {
                panic!("the clip")
            };
            let clip = clip_corners(filter, &to_scene).unwrap();
            assert!((clip.unit - scale).abs() < 1e-12);
            let mut shown = [false; 4];
            for (index, (from, to)) in pieces.into_iter().enumerate() {
                let line = cut_line(&clip, point(at(from)), point(at(to)));
                let near = edge_line(&ring.map(point), point(from), point(to));
                assert!(line.along_edge && near.along_edge);
                assert_eq!(line.plotted.is_empty(), near.plotted.is_empty(), "piece {index}, {off:e} off, turned {turned}, scale {scale}");
                shown[index] = !near.plotted.is_empty();
            }
            if scale == 1.0 {
                for scene in plot(&doc, DisplaySpace::Model) {
                    assert_eq!(lines.map(|line| length(&scene, line) > 0.0), shown, "{off:e} off");
                }
            }
        }
    }
}

/// An insert's transform by that of the block it lies in, rounded once.
#[test]
fn transforms_are_joined_without_the_rounding_of_large_numbers() {
    let inner = Transform::from_translation(Vector3::new(523_417.3, 687_204.9, 0.0));
    let outer = Transform::from_matrix(Matrix4::translation(-3.0 * 523_417.3, -3.0 * 687_204.9, 0.0) * Matrix4::scaling(3.0, 3.0, 3.0));
    let joined = place_within(&inner, &outer);
    let there = place_point(&joined, Vector3::new(7.0, 11.0, 0.0));
    // What is left is that of three times a number, which the outer one holds rounded.
    let [x, y] = [523_417.3_f64, 687_204.9].map(|v| 3.0_f64.mul_add(v, -(3.0 * v)));
    assert_eq!((there.x, there.y), (21.0 + x, 33.0 + y));
}

/// Away from an edge a line goes by where it lies.
#[test]
fn a_line_apart_from_an_edge_of_a_clip_polygon() {
    for (off, shown) in [(0.0, false), (1e-4, false), (-1e-4, true)] {
        let mut doc = CadDocument::new();
        let owner = block(&mut doc, "PART");
        let line = line(&mut doc, Some(owner), (5.0, 7.5 + off), (9.0, 7.5 + off));
        let insert = doc.add_entity(EntityType::Insert(Box::new(Insert::new("PART", Vector3::ZERO)))).unwrap();
        clip(&mut doc, insert, corners(), false);
        for scene in plot(&doc, DisplaySpace::Model) {
            assert!((length(&scene, line) - if shown { 4.0 } else { 0.0 }).abs() < 1e-6, "{off:e} off: {}", length(&scene, line));
        }
    }
}

/// A line with one part on an edge that goes on inside, past a corner that
/// turns inwards, is plotted with that part. On the edge alone it goes.
#[test]
fn a_line_that_goes_on_inside_past_an_inward_corner_stays_whole() {
    // A room with two bays above its lower part; the floors of the bays and
    // the sill between them lie on one line.
    let notched = [(0.0, 0.0), (30.0, 0.0), (30.0, 9.0), (21.0, 9.0), (21.0, 5.0), (17.0, 5.0), (17.0, 9.0), (8.0, 9.0), (8.0, 5.0), (0.0, 5.0)];
    // From, to, and where what is plotted of it begins and ends.
    let cases = [
        ((1.0, 5.0), (7.0, 5.0), None),
        ((18.0, 5.0), (20.0, 5.0), None),
        ((3.0, 5.0), (14.0, 5.0), Some((3.0, 14.0))),
        ((14.0, 5.0), (3.0, 5.0), Some((3.0, 14.0))),
        ((3.0, 5.0), (28.0, 5.0), Some((3.0, 28.0))),
        ((10.0, 5.0), (20.0, 5.0), Some((10.0, 20.0))),
        // From outside over the first floor, and out at the other end.
        ((-6.0, 5.0), (40.0, 5.0), Some((8.0, 30.0))),
        ((3.0, 4.95), (14.0, 4.95), Some((3.0, 14.0))),
        ((1.0, 5.05), (7.0, 5.05), None),
    ];
    for (rotation, at) in [(0.0, Vector3::ZERO), (std::f64::consts::FRAC_PI_2, Vector3::new(410.0, -95.0, 0.0)), (0.45, Vector3::new(1830.5, 6612.25, 0.0))] {
        for reversed in [false, true] {
            let mut doc = CadDocument::new();
            let owner = block(&mut doc, "PART");
            let lines = cases.map(|(from, to, _)| line(&mut doc, Some(owner), from, to));
            let mut single = LwPolyline::from_points([(3.0, 5.0), (14.0, 5.0)].map(point).to_vec());
            single.common.owner_handle = owner;
            let single = doc.add_entity(EntityType::LwPolyline(single)).unwrap();
            let mut insert = Insert::new("PART", at);
            insert.rotation = rotation;
            let insert = doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
            let mut ring = notched.map(point).to_vec();
            if reversed {
                ring.reverse();
            }
            clip(&mut doc, insert, ring, false);
            for scene in plot(&doc, DisplaySpace::Model) {
                assert!((length(&scene, single) - 11.0).abs() < 1e-6, "a polyline of one side");
                for (handle, (from, to, expected)) in lines.iter().zip(cases) {
                    // Back in the coordinates of the block.
                    let (sin, cos) = rotation.sin_cos();
                    let ends: Vec<f64> = scene.strokes.iter().filter(|stroke| stroke.source.handle == *handle).flat_map(|stroke| &stroke.points)
                        .map(|p| (p.x - at.x) * cos + (p.y - at.y) * sin).collect();
                    let shown = (!ends.is_empty()).then(|| ends.iter().fold((f64::MAX, f64::MIN), |(low, high), x| (low.min(*x), high.max(*x))));
                    let whole = expected.map_or(0.0, |(low, high)| high - low);
                    assert!((length(&scene, *handle) - whole).abs() < 1e-6, "{from:?} to {to:?}, turned {rotation}: {shown:?}");
                    if let (Some(shown), Some(expected)) = (shown, expected) {
                        assert!((shown.0 - expected.0).abs() < 1e-6 && (shown.1 - expected.1).abs() < 1e-6, "{from:?} to {to:?}: {shown:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn a_line_that_runs_on_past_the_edge_is_cut_at_its_end() {
    for (boundary, kept) in [(vec![point(LOW), point(HIGH)], 9.0), (corners(), 0.0)] {
        let mut doc = CadDocument::new();
        let owner = block(&mut doc, "PART");
        let over = line(&mut doc, Some(owner), (1.0, 2.0), (20.0, 2.0));
        // A straight piece of a polyline along the edge, and one square to it.
        let mut bent = LwPolyline::from_points([(8.0, 7.5), (12.0, 7.5), (12.0, 9.0)].map(point).to_vec());
        bent.common.owner_handle = owner;
        let bent = doc.add_entity(EntityType::LwPolyline(bent)).unwrap();
        let insert = doc.add_entity(EntityType::Insert(Box::new(Insert::new("PART", Vector3::ZERO)))).unwrap();
        clip(&mut doc, insert, boundary, false);
        for scene in plot(&doc, DisplaySpace::Model) {
            assert!((length(&scene, over) - kept).abs() < 1e-6, "{}", length(&scene, over));
            assert!((length(&scene, bent) - if kept > 0.0 { 4.0 } else { 0.0 }).abs() < 1e-6);
            let ends = scene.strokes.iter().filter(|stroke| stroke.source.handle == over).flat_map(|stroke| &stroke.points);
            assert!(ends.clone().all(|p| (3.0 - 1e-6..=12.0 + 1e-6).contains(&p.x)));
        }
    }
}

#[test]
fn a_line_along_the_edge_of_a_window_goes_from_the_plot_and_stays_on_the_screen() {
    let mut doc = CadDocument::new();
    let drawn: Vec<_> = ON_EDGE.into_iter().chain(BESIDE).collect();
    let lines: Vec<_> = drawn.iter().map(|(from, to)| line(&mut doc, None, *from, *to)).collect();
    let mut view = Viewport::new();
    view.id = 2;
    view.center = Vector3::new(7.5, 4.75, 0.0);
    view.view_center = Vector3::new(7.5, 4.75, 0.0);
    view.width = 9.0;
    view.height = 5.5;
    view.view_height = 5.5;
    view.view_direction = Vector3::UNIT_Z;
    doc.add_entity_to_layout(EntityType::Viewport(Box::new(view)), "Layout1").unwrap();
    let space = DisplaySpace::Layout("Layout1".into());
    for scene in plot(&doc, space.clone()) {
        let expected: Vec<_> = [false; 8].into_iter().chain([true, false]).collect();
        assert_eq!(shown(&scene, &lines, &drawn), expected);
    }
    let screen = compile(&doc, &CompileOptions { space, ..Default::default() });
    let expected: Vec<_> = [true; 8].into_iter().chain([true, false]).collect();
    assert_eq!(shown(&screen, &lines, &drawn), expected);
}
