//! The OUTER hatch style fills each outermost area and stops at its first
//! island, like the solid fill of the same hatch does. The pattern lines
//! used to fill the single largest loop only: they ran across its islands
//! and left every other outer loop empty.
#![cfg(feature = "render")]

use acadrust::entities::{
    BoundaryEdge, BoundaryPath, BoundaryPathFlags, EntityType, Hatch, HatchPattern, HatchPatternLine, HatchStyleType,
    PolylineEdge,
};
use acadrust::render::{compile, CompileOptions};
use acadrust::types::Vector2;
use acadrust::CadDocument;

fn square(x: f64, y: f64, size: f64) -> BoundaryPath {
    let mut path = BoundaryPath::new();
    let points = [(x, y), (x + size, y), (x + size, y + size), (x, y + size)];
    let mut edge = PolylineEdge::new(points.iter().map(|&(a, b)| Vector2::new(a, b)).collect(), true);
    edge.is_closed = true;
    path.add_edge(BoundaryEdge::Polyline(edge));
    path
}

fn hatch(paths: Vec<BoundaryPath>, style: HatchStyleType) -> Hatch {
    let mut pattern = HatchPattern::new("LINES");
    pattern.add_line(HatchPatternLine {
        angle: std::f64::consts::FRAC_PI_4,
        base_point: Vector2::new(0.0, 0.0),
        offset: Vector2::new(-0.25, 0.25),
        dash_lengths: Vec::new(),
    });
    let mut hatch = Hatch::with_pattern(pattern);
    hatch.style = style;
    hatch.paths = paths;
    hatch
}

/// Midpoints of the compiled pattern segments.
fn midpoints(hatch: Hatch) -> Vec<(f64, f64)> {
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    let scene = compile(&doc, &CompileOptions::default());
    scene
        .strokes
        .iter()
        .flat_map(|s| s.points.windows(2).map(|w| ((w[0].x + w[1].x) / 2.0, (w[0].y + w[1].y) / 2.0)).collect::<Vec<_>>())
        .collect()
}

fn inside(p: (f64, f64), x: f64, y: f64, size: f64) -> bool {
    p.0 > x && p.0 < x + size && p.1 > y && p.1 < y + size
}

#[test]
fn outer_style_leaves_an_island_empty() {
    let mids = midpoints(hatch(vec![square(0.0, 0.0, 10.0), square(4.0, 4.0, 2.0)], HatchStyleType::Outer));
    assert!(!mids.is_empty());
    assert!(mids.iter().all(|&p| !inside(p, 4.0, 4.0, 2.0)), "a pattern segment crosses the island");
}

#[test]
fn outer_style_fills_every_outermost_loop() {
    let mids = midpoints(hatch(vec![square(0.0, 0.0, 10.0), square(20.0, 0.0, 4.0)], HatchStyleType::Outer));
    assert!(mids.iter().any(|&p| inside(p, 0.0, 0.0, 10.0)));
    assert!(mids.iter().any(|&p| inside(p, 20.0, 0.0, 4.0)), "the smaller outer loop is left empty");
}

#[test]
fn outer_style_does_not_refill_an_island_inside_an_island() {
    let mids = midpoints(hatch(
        vec![square(0.0, 0.0, 10.0), square(2.0, 2.0, 6.0), square(4.0, 4.0, 2.0)],
        HatchStyleType::Outer,
    ));
    assert!(mids.iter().any(|&p| inside(p, 0.0, 0.0, 10.0) && !inside(p, 2.0, 2.0, 6.0)));
    assert!(mids.iter().all(|&p| !inside(p, 2.0, 2.0, 6.0)), "nothing inside the first island");
}

#[test]
fn an_outer_hatch_keeps_the_hole_only_when_it_is_marked_outermost() {
    for hole_flag in [2, 18] {
        let mut paths = vec![square(0.0, 0.0, 10.0), square(2.0, 2.0, 6.0), square(4.0, 4.0, 2.0)];
        for (path, flags) in paths.iter_mut().zip([1, hole_flag, 0]) {
            path.flags = BoundaryPathFlags::from_bits(flags);
        }
        let mut patterned = hatch(paths, HatchStyleType::Outer);
        let mids = midpoints(patterned.clone());
        assert_eq!(mids.iter().any(|&p| inside(p, 4.0, 4.0, 2.0)), hole_flag == 2);

        patterned.is_solid = true;
        let reported = patterned.area();
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Hatch(Box::new(patterned))).unwrap();
        let scene = compile(&doc, &CompileOptions::default());
        let area: f64 = scene.fills.iter().flat_map(|fill| fill.triangles.as_chunks::<3>().0)
            .map(|&[a, b, c]| (b - a).cross(&(c - a)).length() * 0.5)
            .sum();
        let expected = if hole_flag == 2 { 100.0 } else { 64.0 };
        assert!((area - expected).abs() < 1e-9, "hole mark {hole_flag}: area {area}");
        assert!((reported.unwrap() - expected).abs() < 1e-9, "hole mark {hole_flag}: reported {reported:?}");
    }
}

#[test]
fn normal_style_still_alternates() {
    let mids = midpoints(hatch(
        vec![square(0.0, 0.0, 10.0), square(2.0, 2.0, 6.0), square(4.0, 4.0, 2.0)],
        HatchStyleType::Normal,
    ));
    assert!(mids.iter().any(|&p| inside(p, 4.0, 4.0, 2.0)), "the island inside the island is filled again");
    assert!(mids.iter().all(|&p| !(inside(p, 2.0, 2.0, 6.0) && !inside(p, 4.0, 4.0, 2.0))));
}

/// Whether the hatch fills `at`, as a pattern and, the same, as a solid fill.
fn painted(mut hatch: Hatch, at: (f64, f64)) -> bool {
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Hatch(Box::new(hatch.clone()))).unwrap();
    // The lines are 0.35 apart: one passes each place that is filled.
    let lines = compile(&doc, &CompileOptions::default()).strokes.iter().any(|stroke| {
        let (a, b) = (stroke.points[0], stroke.points[1]);
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        let along = ((at.0 - a.x) * dx + (at.1 - a.y) * dy) / (dx * dx + dy * dy);
        (0.0..=1.0).contains(&along) && (a.x + dx * along - at.0).hypot(a.y + dy * along - at.1) < 0.2
    });
    hatch.is_solid = true;
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    let solid = compile(&doc, &CompileOptions::default()).fills.iter().flat_map(|fill| fill.triangles.as_chunks::<3>().0).any(|t| {
        let side = |i: usize| {
            let (a, b) = (t[i], t[(i + 1) % 3]);
            (b.x - a.x) * (at.1 - a.y) - (b.y - a.y) * (at.0 - a.x)
        };
        let sides = [side(0), side(1), side(2)];
        sides.iter().all(|s| *s > 0.0) || sides.iter().all(|s| *s < 0.0)
    });
    assert_eq!(lines, solid, "pattern and solid fill at {at:?}");
    solid
}

/// The box of a text is kept clear in a NORMAL hatch, where two of them
/// overlap and in a hole as well, and it is never filled.
#[test]
fn a_text_box_only_keeps_clear() {
    // A room with a hole, and two labels close to each other; a label in
    // the hole. The neighbour shares a side with the room, or is away.
    for neighbour in [20.0, 30.0] {
        let mut paths = vec![square(0.0, 0.0, 20.0), square(11.0, 11.0, 7.0), square(neighbour, 0.0, 5.0), square(13.0, 13.0, 3.0)];
        paths.extend([square(2.0, 2.0, 4.0), square(4.0, 4.0, 4.0)]);
        for (path, flags) in paths.iter_mut().zip([1, 16, 1, 8, 8, 8]) {
            path.flags = BoundaryPathFlags::from_bits(flags);
        }
        let hatch = hatch(paths, HatchStyleType::Normal);
        let fills = |at| painted(hatch.clone(), at);
        assert!(fills((9.1, 2.7)) && fills((neighbour + 2.1, 2.3)));
        assert!(!fills((12.1, 11.9)), "the hole");
        assert!(!fills((14.1, 14.6)), "the label in the hole, neighbour at {neighbour}");
        assert!(!fills((3.1, 2.7)), "a label");
        assert!(!fills((5.1, 4.7)) && !fills((7.1, 7.3)), "where two labels overlap");
    }
}

/// AutoCAD gives each text in a hatched room a box of its own, marked 24, an
/// outermost loop and a text box. It is left empty, also where the boxes of
/// two lines lie over each other, in the styles NORMAL and OUTER alike.
#[test]
fn the_boxes_of_two_lines_of_text_in_a_room_stay_empty() {
    let corners = |x0: f64, y0: f64, x1: f64, y1: f64, flags: u32| {
        let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].map(|(x, y)| Vector2::new(x, y));
        let mut path = BoundaryPath::with_flags(BoundaryPathFlags::from_bits(flags));
        path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(corners.to_vec(), true)));
        path
    };
    for style in [HatchStyleType::Normal, HatchStyleType::Outer] {
        let room = hatch(vec![
            corners(30.0, 170.0, 140.0, 237.0, 7),
            corners(89.436, 201.185, 115.609, 211.488, 24),
            corners(40.749, 205.746, 70.822, 213.251, 24),
            corners(40.707, 200.621, 74.733, 208.382, 24),
        ], style);
        for (at, expected) in [
            ((100.1, 206.3), false), ((55.2, 211.1), false), ((55.2, 203.4), false),
            // In both lines, in the lower alone beside the end of the upper, between the texts, and in the open room.
            ((55.2, 207.1), false), ((72.3, 207.1), false), ((82.1, 206.4), true), ((60.3, 185.2), true),
        ] {
            assert_eq!(painted(room.clone(), at), expected, "{style:?} at {at:?}");
        }
    }
}

/// An OUTER hatch without a loop marked outer or outermost is not plotted.
#[test]
fn an_outer_hatch_without_a_marked_loop_plots_nothing() {
    for (marks, plots) in [([0, 0], false), ([0, 8], false), ([8, 0], false), ([0, 16], true), ([1, 8], true)] {
        for solid in [false, true] {
            let mut paths = vec![square(0.0, 0.0, 10.0), square(3.0, 3.0, 4.0)];
            for (path, flags) in paths.iter_mut().zip(marks) {
                path.flags = BoundaryPathFlags::from_bits(flags);
            }
            let mut hatch = hatch(paths, HatchStyleType::Outer);
            hatch.is_solid = solid;
            let mut doc = CadDocument::new();
            doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
            let scene = compile(&doc, &CompileOptions { skip_non_plot_layers: true, ..Default::default() });
            assert_eq!(!scene.strokes.is_empty() || !scene.fills.is_empty(), plots, "marks {marks:?}, solid: {solid}");
        }
    }
}

/// Of the marked loops of an OUTER hatch what lies in an odd number is
/// filled; a loop without a mark cuts nothing, also the box of a text. One
/// that is marked as well is kept clear.
/// The pattern and the solid fill agree.
#[test]
fn an_outer_hatch_counts_its_marked_loops() {
    // Two that share a side, one over both, and one inside the first.
    let loops = |last: u32| {
        let mut paths = vec![square(0.0, 0.0, 10.0), square(10.0, 0.0, 10.0), square(6.0, 6.0, 8.0), square(1.0, 1.0, 4.0)];
        for path in &mut paths {
            path.flags = BoundaryPathFlags::from_bits(1);
        }
        paths[3].flags = BoundaryPathFlags::from_bits(last);
        hatch(paths, HatchStyleType::Outer)
    };
    for (at, expected) in [((8.1, 3.3), true), ((17.2, 3.1), true), ((8.1, 8.4), false), ((12.1, 8.4), false), ((10.3, 12.1), true)] {
        assert_eq!(painted(loops(1), at), expected, "{at:?}");
    }
    for (mark, expected) in [(1, false), (16, false), (24, false), (0, true), (2, true), (8, true)] {
        assert_eq!(painted(loops(mark), (3.1, 2.7)), expected, "mark {mark} on the inner loop");
    }
}

/// A loop whose edges are stored out of order is filled as if in order, and
/// one with a gap is filled too: each line of the pattern runs from crossing
/// to crossing, and the one through the gap is missing.
#[test]
fn a_loop_with_its_edges_out_of_order_or_a_gap_is_filled() {
    use acadrust::entities::LineEdge;

    let corners = [(0.0, 0.0), (12.0, 0.0), (12.0, 8.0), (0.0, 8.0)];
    let side = |from: usize, to: (f64, f64)| (corners[from], to);
    let whole = [side(0, corners[1]), side(1, corners[2]), side(2, corners[3]), side(3, corners[0])];
    let back = |(a, b)| (b, a);
    for (name, edges, lines) in [
        ("in order", whole.to_vec(), 4),
        ("out of order", vec![whole[0], whole[2], whole[1], whole[3]], 4),
        ("out of order and one turned round", vec![whole[0], back(whole[2]), whole[1], whole[3]], 4),
        ("open by a quarter of a side", vec![whole[0], whole[1], whole[2], side(3, (0.0, 2.0))], 3),
    ] {
        let mut path = BoundaryPath::new();
        for ((x0, y0), (x1, y1)) in edges {
            path.add_edge(BoundaryEdge::Line(LineEdge { start: Vector2::new(x0, y0), end: Vector2::new(x1, y1) }));
        }
        let mut level = HatchPattern::new("LEVEL");
        level.add_line(HatchPatternLine {
            angle: 0.0, base_point: Vector2::new(0.0, 1.0), offset: Vector2::new(0.0, 2.0), dash_lengths: Vec::new(),
        });
        let mut doc = CadDocument::new();
        let mut patterned = Hatch::with_pattern(level);
        patterned.paths = vec![path.clone()];
        let patterned = doc.add_entity(EntityType::Hatch(Box::new(patterned))).unwrap();
        let mut solid = Hatch::solid();
        solid.paths = vec![path];
        doc.add_entity(EntityType::Hatch(Box::new(solid))).unwrap();
        let scene = compile(&doc, &CompileOptions::default());
        let drawn: Vec<f64> = scene.strokes.iter().filter(|stroke| stroke.source.handle == patterned)
            .map(|stroke| (stroke.points[1].x - stroke.points[0].x).abs()).collect();
        assert_eq!(drawn.len(), lines, "{name}: {drawn:?}");
        assert!(drawn.iter().all(|length| (length - 12.0).abs() < 1e-9), "{name}: {drawn:?}");
        let area: f64 = scene.fills.iter().flat_map(|fill| fill.triangles.as_chunks::<3>().0)
            .map(|&[a, b, c]| (b - a).cross(&(c - a)).length() * 0.5).sum();
        assert!((area - 96.0).abs() < 1e-9, "{name}: filled {area}");
    }
}

/// A chain of edges that has closed on itself is not out of order, wherever
/// the next one begins: here a slot with round ends, stored from its far
/// corner.
#[test]
fn two_closed_chains_in_one_loop_are_each_filled() {
    use acadrust::entities::{CircularArcEdge, LineEdge};
    use std::f64::consts::{FRAC_PI_2, PI};

    let line = |x0: f64, y0: f64, x1: f64, y1: f64| BoundaryEdge::Line(LineEdge { start: Vector2::new(x0, y0), end: Vector2::new(x1, y1) });
    let end = |x: f64, from: f64| BoundaryEdge::CircularArc(CircularArcEdge {
        center: Vector2::new(x, 2.0), radius: 2.0, start_angle: from, end_angle: from + PI, counter_clockwise: true,
    });
    let room = [line(0.0, 0.0, 10.0, 0.0), line(10.0, 0.0, 10.0, 8.0), line(10.0, 8.0, 0.0, 8.0), line(0.0, 8.0, 0.0, 0.0)];
    let slot = [line(-6.0, 4.0, -16.0, 4.0), end(-16.0, FRAC_PI_2), line(-16.0, 0.0, -6.0, 0.0), end(-6.0, -FRAC_PI_2)];
    let mixed = [room[0].clone(), room[2].clone(), room[1].clone(), room[3].clone()];
    for (name, first) in [("in order", room), ("the first out of order", mixed)] {
        let mut path = BoundaryPath::new();
        for edge in first.into_iter().chain(slot.clone()) {
            path.add_edge(edge);
        }
        let mut solid = Hatch::solid();
        solid.paths.push(path);
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Hatch(Box::new(solid))).unwrap();
        let area: f64 = compile(&doc, &CompileOptions::default()).fills.iter().flat_map(|fill| fill.triangles.as_chunks::<3>().0)
            .map(|&[a, b, c]| (b - a).cross(&(c - a)).length() * 0.5).sum();
        assert!((area - (80.0 + 40.0 + 4.0 * PI)).abs() < 0.1, "{name}: filled {area}");
    }
}

/// A line of the pattern that falls on a side of a loop is not plotted, on
/// any side of any loop; the next ones are.
#[test]
fn a_hatch_line_along_a_side_is_not_plotted() {
    for far in [0.0, 1.8e8] {
        for (angle, offset) in [(0.0, Vector2::new(0.0, 3.0)), (std::f64::consts::FRAC_PI_2, Vector2::new(3.0, 0.0))] {
            let mut pattern = HatchPattern::new("SIDES");
            pattern.add_line(HatchPatternLine { angle, base_point: Vector2::new(far, far), offset, dash_lengths: Vec::new() });
            // Lines at 0, 3, 6, 9, 12: on the outer sides, and two on those of the hole.
            let mut hatch = Hatch::with_pattern(pattern);
            hatch.paths = vec![square(far, far, 12.0), square(far + 3.0, far + 3.0, 6.0)];
            hatch.paths[0].flags = BoundaryPathFlags::from_bits(1);
            let mut doc = CadDocument::new();
            doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
            let scene = compile(&doc, &CompileOptions { skip_non_plot_layers: true, ..Default::default() });
            let mut drawn: Vec<(f64, f64)> = scene.strokes.iter().map(|stroke| {
                let (a, b) = (stroke.points[0], stroke.points[1]);
                let across = if angle == 0.0 { a.y } else { a.x };
                ((across - far).round(), (b - a).length().round())
            }).collect();
            drawn.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
            // At 3 and 9 the pieces beside the hole stay, the one along it goes.
            assert_eq!(drawn, [(3.0, 3.0), (3.0, 3.0), (6.0, 3.0), (6.0, 3.0), (9.0, 3.0), (9.0, 3.0)], "{angle} at {far:e}");
        }
    }
}

/// Two outer loops that overlap without nesting are both outermost, as the
/// solid fill nests them: the overlap is hatched, like the solid fill fills
/// it.
#[test]
fn outer_style_overlapping_outer_loops_are_both_filled_like_the_solid_fill() {
    // Neither loop contains the first vertex of the other.
    let mids = midpoints(hatch(vec![square(0.0, 0.0, 10.0), square(6.0, -4.0, 10.0)], HatchStyleType::Outer));
    assert!(mids.iter().any(|&p| inside(p, 6.0, 0.0, 4.0) && p.1 < 6.0), "the overlap is left empty");
    assert!(mids.iter().any(|&p| inside(p, 10.0, -4.0, 6.0)));
}
