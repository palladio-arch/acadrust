//! A plotted line that runs exactly along the edge of a clip: it stays at a
//! block clipped by a rectangle stored as two corners, and goes at a clip
//! stored as a polygon, at an inverted one and at a viewport.
#![cfg(feature = "render")]

use acadrust::entities::{EntityType, Insert, Line, LwPolyline, Viewport};
use acadrust::objects::{Dictionary, ObjectType, SpatialFilter};
use acadrust::render::{compile, compile_with, CompileOptions, DisplaySpace, Scene, SheetOptions};
use acadrust::tables::BlockRecord;
use acadrust::types::{Handle, Matrix4, Vector2, Vector3};
use acadrust::CadDocument;

const LOW: (f64, f64) = (3.0, 2.0);
const HIGH: (f64, f64) = (12.0, 7.5);

fn point((x, y): (f64, f64)) -> Vector2 {
    Vector2::new(x, y)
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
