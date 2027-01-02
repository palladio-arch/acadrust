#![cfg(feature = "render")]

use acadrust::entities::{EntityType, Line, LwPolyline, Point, Polyline2D, Polyline3D, PolylineFlags, Spline, Vertex2D, VertexFlags};
use acadrust::render::{compile, compile_with, CompileLimit, CompileOptions, Curve, LinetypeMode, Scene, SheetOptions};
use acadrust::tables::{LineType, LineTypeElement};
use acadrust::types::{Handle, Vector2, Vector3};
use acadrust::CadDocument;

fn point(x: f64, y: f64) -> Vector2 {
    Vector2::new(x, y)
}

#[test]
fn splframe_plots_only_the_spline_fit_3d_polyline_control_polygon() {
    let mut doc = CadDocument::new();
    let mut flat = Polyline2D::new();
    flat.flags = PolylineFlags::SPLINE_FIT;
    for (x, y, flag) in [(0.0, 0.0, VertexFlags::SPLINE_VERTEX), (4.0, 1.0, VertexFlags::SPLINE_VERTEX),
        (8.0, 0.0, VertexFlags::SPLINE_VERTEX), (2.0, 30.0, VertexFlags::SPLINE_CONTROL),
        (6.0, 30.0, VertexFlags::SPLINE_CONTROL)] {
        let mut vertex = Vertex2D::new(Vector3::new(x, y, 0.0));
        vertex.flags = flag;
        flat.vertices.push(vertex);
    }
    let mut spatial = Polyline3D::from_points(flat.vertices.iter().map(|v| v.location + Vector3::UNIT_Z).collect());
    spatial.flags.spline_fit = true;
    for (vertex, flat) in spatial.vertices.iter_mut().zip(&flat.vertices) {
        vertex.flags = i32::from(flat.flags.bits()) | 32;
    }
    let flat = doc.add_entity(EntityType::Polyline2D(Box::new(flat))).unwrap();
    let spatial = doc.add_entity(EntityType::Polyline3D(Box::new(spatial))).unwrap();
    let spline = doc.add_entity(EntityType::Spline(Box::new(Spline::from_control_points(2, vec![
        Vector3::ZERO, Vector3::new(4.0, 20.0, 0.0), Vector3::new(8.0, 0.0, 0.0),
    ])))).unwrap();
    let options = CompileOptions { skip_non_plot_layers: true, ..Default::default() };
    for enabled in [false, true] {
        doc.header.spline_frame = enabled;
        let sheet = compile_with(&doc, &options, &SheetOptions::default()).unwrap();
        let stand_in = |handle| sheet.diagnostics.iter().any(|entry| {
            entry.source.object.handle == handle && entry.kind == acadrust::render::DiagnosticKind::GeometryStandIn
        });
        assert!(stand_in(flat) && stand_in(spatial) && !stand_in(spline));
        let scene = sheet.scene;
        for handle in [flat, spatial, spline] {
            let points: Vec<_> = scene.strokes.iter().filter(|s| s.source.handle == handle)
                .flat_map(|s| &s.points).collect();
            assert!(!points.is_empty(), "missing curve for {handle:?}");
            let frame_y = if handle == spline { 20.0 } else { 30.0 };
            let has_frame = points.iter().any(|p| (p.y - frame_y).abs() < 1e-9);
            assert_eq!(has_frame, enabled && handle == spatial, "control polygon for {handle:?}");
        }
    }
}

#[test]
fn a_fit_point_spline_uses_the_cubic_between_the_points() {
    let mut doc = CadDocument::new();
    let fit = vec![Vector3::ZERO, Vector3::new(1.0, 1.0, 0.0), Vector3::new(2.0, 0.0, 0.0)];
    let handle = doc.add_entity(EntityType::Spline(Box::new(Spline::from_fit_points(fit)))).unwrap();
    let scene = compile(&doc, &CompileOptions::default());
    let stroke = scene.strokes.iter().find(|s| s.source.handle == handle).unwrap();
    let [Curve::Cubic { p0, p1, p2, p3, .. }, Curve::Cubic { .. }] = stroke.curves.as_slice() else {
        panic!("expected one analytic cubic per fit interval");
    };
    let midpoint = (*p0 + *p1 * 3.0 + *p2 * 3.0 + *p3) / 8.0;
    assert!((midpoint - Vector3::new(0.5, 0.6875, 0.0)).length() < 1e-9, "{midpoint:?}");
    assert!(stroke.points.iter().any(|point| point.x > 0.25 && point.x < 0.75 && point.y > point.x + 0.1));
}

#[test]
#[expect(clippy::iter_over_hash_type, reason = "independent layout flag changes do not depend on iteration order")]
fn the_plotted_cross_and_circle_of_a_point_use_hairlines() {
    let mut doc = CadDocument::new();
    for object in doc.objects.values_mut() {
        if let acadrust::objects::ObjectType::Layout(layout) = object {
            layout.plot_flags.print_lineweights = true;
        }
    }
    doc.header.point_display_mode = 35;
    doc.header.point_display_size = 18.0;
    let mut mark = Point::at(Vector3::ZERO);
    mark.common.line_weight = acadrust::types::LineWeight::Value(70);
    let handle = doc.add_entity(EntityType::Point(mark)).unwrap();
    let options = CompileOptions { skip_non_plot_layers: true, ..Default::default() };
    let scene = compile(&doc, &options);
    let marks: Vec<_> = scene.strokes.iter().filter(|stroke| stroke.source.handle == handle).collect();
    assert_eq!(marks.len(), 3);
    assert!(marks.iter().all(|stroke| stroke.style.lineweight_mm == 0.0));
    assert!(marks.iter().filter(|stroke| stroke.points.len() == 2).all(|stroke| {
        ((stroke.points[1] - stroke.points[0]).length() - 36.0).abs() < 1e-9
    }));
    assert_eq!(marks.iter().filter(|stroke| stroke.points.len() == 2).count(), 2);
    assert!(marks.iter().any(|stroke| matches!(stroke.curves.as_slice(),
        [Curve::Elliptic { u, .. }] if (u.length() - 9.0).abs() < 1e-9)));
}

#[test]
fn a_thick_line_plots_the_four_edges_of_its_extrusion() {
    let mut doc = CadDocument::new();
    let start = Vector3::new(0.0, 1.0, 0.0);
    let end = Vector3::new(8.0, 3.0, 0.0);
    let mut line = Line::from_points(start, end);
    line.thickness = 5.0;
    line.normal = Vector3::new(0.0, 0.6, 0.8);
    let offset = line.normal * line.thickness;
    let handle = doc.add_entity(EntityType::Line(line)).unwrap();
    let options = CompileOptions { skip_non_plot_layers: true, ..Default::default() };
    let scene = compile(&doc, &options);
    assert!(scene.fills.is_empty());
    let outline = scene.strokes.iter().find(|stroke| stroke.source.handle == handle).unwrap();
    assert_eq!(outline.points, [start, end, end + offset, start + offset, start]);
}

#[test]
fn a_lightweight_taper_replaces_the_constant_width_even_at_zero() {
    let mut doc = CadDocument::new();
    let mut polyline = LwPolyline::from_points(vec![point(0.0, 0.0), point(12.0, 0.0)]);
    polyline.constant_width = 8.0;
    polyline.vertices[0].start_width = 0.0;
    polyline.vertices[0].end_width = 4.0;
    let handle = doc.add_entity(EntityType::LwPolyline(polyline)).unwrap();
    let scene = compile(&doc, &CompileOptions::default());
    assert_taper(&scene, handle);
}

#[test]
fn an_old_style_segment_can_start_at_zero_width() {
    let mut doc = CadDocument::new();
    let mut polyline = Polyline2D::new();
    polyline.start_width = 8.0;
    polyline.end_width = 8.0;
    let mut vertex = Vertex2D::new(Vector3::ZERO);
    vertex.end_width = 4.0;
    polyline.vertices.push(vertex);
    polyline.vertices.push(Vertex2D::new(Vector3::UNIT_X * 12.0));
    let handle = doc.add_entity(EntityType::Polyline2D(Box::new(polyline))).unwrap();
    assert_taper(&compile(&doc, &CompileOptions::default()), handle);
}

fn assert_taper(scene: &Scene, handle: Handle) {
    let width_at = |x: f64| scene.fills.iter().filter(|f| f.source.handle == handle)
        .flat_map(|f| &f.triangles).filter(|p| (p.x - x).abs() < 1e-9)
        .map(|p| 2.0 * p.y.abs()).reduce(f64::max).unwrap();
    assert!((width_at(12.0) - 4.0).abs() < 1e-9);
    assert!(width_at(0.0) < 1e-9, "taper starts {} units wide, not at a point", width_at(0.0));
}

fn paint_covers(scene: &Scene, handle: Handle, sample: Vector2) -> bool {
    scene.fills.iter().filter(|f| f.source.handle == handle).flat_map(|f| f.triangles.as_chunks::<3>().0).any(|tri| {
        let side = |a: Vector3, b: Vector3| (b.x - a.x) * (sample.y - a.y) - (b.y - a.y) * (sample.x - a.x);
        let cross = [side(tri[0], tri[1]), side(tri[1], tri[2]), side(tri[2], tri[0])];
        cross.iter().sum::<f64>().abs() > 1e-9
            && (cross.iter().all(|s| *s >= 0.0) || cross.iter().all(|s| *s <= 0.0))
    })
}

#[test]
fn wide_polyline_ink_connects_across_outer_corners_and_the_closing_seam() {
    let mut doc = CadDocument::new();
    let mut polyline = LwPolyline::from_points(vec![point(0.0, 0.0), point(10.0, 0.0), point(10.0, 10.0), point(0.0, 10.0)]);
    polyline.constant_width = 4.0;
    polyline.is_closed = true;
    let light = doc.add_entity(EntityType::LwPolyline(polyline)).unwrap();
    let mut polyline = Polyline2D::new();
    polyline.start_width = 4.0;
    polyline.end_width = 4.0;
    polyline.close();
    for (x, y) in [(20.0, 0.0), (30.0, 0.0), (30.0, 10.0), (20.0, 10.0)] {
        polyline.vertices.push(Vertex2D::new(Vector3::new(x, y, 0.0)));
    }
    let old = doc.add_entity(EntityType::Polyline2D(Box::new(polyline))).unwrap();
    let scene = compile(&doc, &CompileOptions::default());
    for (handle, x) in [(light, 0.0), (old, 20.0)] {
        assert!(paint_covers(&scene, handle, point(x + 5.0, -0.5)), "straight segment did not fill");
        assert!(paint_covers(&scene, handle, point(x + 11.5, -1.5)), "outer edges do not meet at the corner of {handle:?}");
        assert!(paint_covers(&scene, handle, point(x - 1.5, -1.5)), "outer edges do not meet at the closing corner of {handle:?}");
    }
}

#[test]
fn a_wide_straight_run_ends_on_the_radius_of_the_arc_it_runs_into() {
    // The arc leaves (10, 0) at 45 degrees and arrives at (10, 10) at 135.
    // Walked the other way the run leaves the arc, and starts square.
    let bulge = std::f64::consts::FRAC_PI_8.tan();
    for reversed in [false, true] {
        let mut doc = CadDocument::new();
        let mut points = vec![point(0.0, 0.0), point(10.0, 0.0), point(10.0, 10.0)];
        if reversed { points.reverse(); }
        let mut polyline = LwPolyline::from_points(points);
        polyline.constant_width = 2.0;
        polyline.vertices[usize::from(!reversed)].bulge = if reversed { -bulge } else { bulge };
        let handle = doc.add_entity(EntityType::LwPolyline(polyline)).unwrap();
        let scene = compile(&doc, &CompileOptions::default());
        // The outer edge runs on to (11, -1), on the radius through the corner.
        assert_eq!(paint_covers(&scene, handle, point(10.85, -0.95)), !reversed, "reversed {reversed}");
        assert!(!paint_covers(&scene, handle, point(11.05, -0.95)));
        // The free end of the arc is square to its tangent, not to a chord.
        assert!(paint_covers(&scene, handle, point(10.68, 10.67)), "reversed {reversed}: skewed arc end");
        assert!(!paint_covers(&scene, handle, point(10.67, 10.69)));
    }
}

#[test]
fn a_wide_run_is_cut_back_and_drawn_out_along_the_radius_at_a_sharp_turn() {
    let mut polyline = LwPolyline::from_points(vec![point(0.0, 0.0), point(5.0, 1.0), point(10.0, 0.0), point(11.0, 4.0)]);
    polyline.vertices[0].bulge = 0.5;
    polyline.constant_width = 1.5;
    polyline.is_closed = true;
    let mut doc = CadDocument::new();
    let open = LwPolyline { is_closed: false, ..polyline.clone() };
    let handle = doc.add_entity(EntityType::LwPolyline(polyline)).unwrap();
    let open = doc.add_entity(EntityType::LwPolyline(open)).unwrap();
    let scene = compile(&doc, &CompileOptions::default());
    // The closing run ends from (1.058, 1.183) to (-1.058, -1.183).
    assert!(paint_covers(&scene, handle, point(-0.94, -1.10)), "drawn out to a point");
    assert!(!paint_covers(&scene, handle, point(0.058, 0.66)), "cut back on the other side");
    // The run after the arc starts square; its edge is not drawn back.
    assert!(!paint_covers(&scene, open, point(4.14, 1.68)));
}

#[test]
fn a_wide_arc_on_a_sheet_keeps_to_its_radius() {
    for radius in [1.0, 70.0, 400.0] {
        let mut doc = CadDocument::new();
        let mut polyline = LwPolyline::from_points(vec![point(-radius, 0.0), point(radius, 0.0)]);
        polyline.constant_width = 1.0;
        polyline.vertices[0].bulge = -1.0;
        let handle = doc.add_entity_to_layout(EntityType::LwPolyline(polyline), "Layout1").unwrap();
        doc.header.measurement = 1;
        let options = CompileOptions { space: acadrust::render::DisplaySpace::Layout("Layout1".into()), ..Default::default() };
        let scene = compile(&doc, &options);
        let outer = radius + 0.5;
        for degrees in 1..180 {
            let (sin, cos) = (f64::from(degrees) + 0.3).to_radians().sin_cos();
            assert!(paint_covers(&scene, handle, point(cos, sin) * (outer - 0.0101)), "radius {radius} at {degrees}");
        }
        assert!(scene.fills.iter().map(|fill| fill.triangles.len()).sum::<usize>() < 6 * 720);
    }
}

#[test]
fn a_restarted_pattern_when_each_leg_is_solid_keeps_the_corner() {
    let mut doc = dashed_drawing();
    let mut polyline = LwPolyline::from_points(vec![point(0.0, 0.0), point(2.0, 0.0), point(2.0, 2.0)]);
    polyline.constant_width = 2.0;
    polyline.common.linetype = "Dashes".into();
    polyline.plinegen = false;
    let handle = doc.add_entity(EntityType::LwPolyline(polyline)).unwrap();
    assert!(paint_covers(&compile(&doc, &CompileOptions::default()), handle, point(2.5, -0.5)));
}

#[test]
fn a_wide_dotted_polyline_keeps_the_dot_positions() {
    let mut doc = CadDocument::new();
    let mut pattern = LineType::new("Dots");
    pattern.elements = vec![LineTypeElement::dash(0.0), LineTypeElement::space(2.0)];
    pattern.pattern_length = 2.0;
    doc.line_types.add(pattern).unwrap();
    let mut polyline = LwPolyline::from_points(vec![point(0.0, 0.0), point(6.0, 0.0)]);
    polyline.constant_width = 2.0;
    polyline.common.linetype = "Dots".into();
    let handle = doc.add_entity(EntityType::LwPolyline(polyline)).unwrap();
    let scene = compile(&doc, &CompileOptions::default());
    let dots: Vec<_> = scene.strokes.iter().filter(|stroke| stroke.dot && stroke.source.handle == handle)
        .map(|stroke| stroke.points[0]).collect();
    assert_eq!(dots, [Vector3::ZERO, Vector3::UNIT_X * 2.0, Vector3::UNIT_X * 4.0]);
}

#[test]
fn plotted_wide_pattern_dots_span_the_width_as_hairlines() {
    let mut doc = CadDocument::new();
    let mut pattern = LineType::new("DOTDASH");
    pattern.elements = vec![LineTypeElement::dash(4.0), LineTypeElement::space(2.0),
        LineTypeElement::dot(), LineTypeElement::space(2.0)];
    pattern.pattern_length = 8.0;
    doc.line_types.add(pattern).unwrap();
    let mut line = LwPolyline::from_points(vec![point(0.0, 0.0), point(16.0, 0.0)]);
    line.constant_width = 6.0;
    line.common.linetype = "DOTDASH".into();
    let handle = doc.add_entity(EntityType::LwPolyline(line)).unwrap();
    let options = CompileOptions { skip_non_plot_layers: true, ..Default::default() };
    let scene = compile(&doc, &options);
    let marks: Vec<_> = scene.strokes.iter().filter(|stroke| stroke.source.handle == handle).collect();
    for x in [4.0, 12.0] {
        assert!(marks.iter().any(|stroke| !stroke.dot && stroke.style.lineweight_mm == 0.0
            && stroke.points.len() == 2 && stroke.points.iter().all(|p| (p.x - x).abs() < 1e-9)
            && ((stroke.points[1].y - stroke.points[0].y).abs() - 6.0).abs() < 1e-9),
            "no hairline across the band at {x}");
    }
}

#[test]
fn a_dashed_band_in_an_uneven_insert_is_as_wide_as_the_solid_one() {
    use acadrust::entities::Insert;
    use acadrust::tables::BlockRecord;

    let mut doc = CadDocument::new();
    let mut pattern = LineType::new("DOTDASH");
    pattern.elements = vec![LineTypeElement::dash(4.0), LineTypeElement::space(2.0),
        LineTypeElement::dot(), LineTypeElement::space(2.0)];
    pattern.pattern_length = 8.0;
    doc.line_types.add(pattern).unwrap();
    let mut block = BlockRecord::new("BAND");
    block.handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).unwrap();
    let mut band = LwPolyline::from_points(vec![point(0.0, 0.0), point(16.0, 0.0)]);
    band.constant_width = 2.0;
    band.common.owner_handle = owner;
    let solid = doc.add_entity(EntityType::LwPolyline(band.clone())).unwrap();
    band.common.linetype = "DOTDASH".into();
    let dashed = doc.add_entity(EntityType::LwPolyline(band)).unwrap();
    doc.add_entity(EntityType::Insert(Box::new(Insert::new("BAND", Vector3::ZERO).with_scale(2.0, 4.0, 1.0)))).unwrap();
    let options = CompileOptions { skip_non_plot_layers: true, ..Default::default() };
    let scene = compile(&doc, &options);
    for handle in [solid, dashed] {
        let fills = scene.fills.iter().filter(|fill| fill.source.handle == handle).flat_map(|fill| &fill.triangles);
        assert!(fills.clone().count() > 0);
        assert!(fills.clone().all(|p| (p.y.abs() - 4.0).abs() < 1e-9), "band of {handle:?} is not 8 wide");
    }
    let dots: Vec<_> = scene.strokes.iter().filter(|stroke| stroke.source.handle == dashed).collect();
    assert!(!dots.is_empty());
    assert!(dots.iter().all(|dot| ((dot.points[1].y - dot.points[0].y).abs() - 8.0).abs() < 1e-9));
}

#[test]
fn a_plotted_wide_line_has_closed_corners_only_when_its_linetype_is_continuous() {
    let dashes = || vec![LineTypeElement::dash(3.0), LineTypeElement::space(2.0)];
    let dots = vec![LineTypeElement::dash(3.0), LineTypeElement::space(1.0), LineTypeElement::dot(),
        LineTypeElement::space(1.0)];
    // Two periods of 5 on a path of 10: along the whole path the middle dash
    // runs over the corner, and from corner to corner two dashes meet there.
    for (elements, length, plinegen, closed) in [
        (Vec::new(), 0.0, true, true),
        (dashes(), 5.0, true, false),
        (dashes(), 5.0, false, false),
        (dots, 5.0, true, false),
        // Without a length of its own the pattern is drawn unbroken.
        (dashes(), 0.0, true, false),
        // Each leg is shorter than the pattern and unbroken.
        (vec![LineTypeElement::dash(30.0), LineTypeElement::space(20.0)], 50.0, false, false),
    ] {
        let mut doc = CadDocument::new();
        let mut pattern = LineType::new("CORNER");
        pattern.elements = elements;
        pattern.pattern_length = length;
        doc.line_types.add(pattern).unwrap();
        let mut polyline = LwPolyline::from_points(vec![point(0.0, 0.0), point(5.0, 0.0), point(5.0, 5.0)]);
        polyline.constant_width = 2.0;
        polyline.plinegen = plinegen;
        polyline.common.linetype = "CORNER".into();
        let handle = doc.add_entity(EntityType::LwPolyline(polyline)).unwrap();
        let options = CompileOptions { skip_non_plot_layers: true, ..Default::default() };
        let scene = compile(&doc, &options);
        assert!(paint_covers(&scene, handle, point(4.5, -0.5)) && paint_covers(&scene, handle, point(5.5, 0.5)));
        assert_eq!(paint_covers(&scene, handle, point(5.5, -0.5)), closed, "length {length}, plinegen {plinegen}");
    }
}

#[test]
fn a_plotted_wide_arc_lays_its_dashes_along_its_outer_edge() {
    // The outer edge is 6 pi = 18.85 long: three patterns of 5, and end
    // dashes of 3.425. A radius of 5 makes those 2.854, and the gaps 1.667.
    let mut doc = dashed_drawing();
    let mut arc = LwPolyline::from_points(vec![point(-5.0, 0.0), point(5.0, 0.0)]);
    arc.vertices[0].bulge = 1.0;
    arc.constant_width = 2.0;
    arc.common.linetype = "Dashes".into();
    let handle = doc.add_entity(EntityType::LwPolyline(arc)).unwrap();
    let options = CompileOptions { skip_non_plot_layers: true, ..Default::default() };
    let scene = compile(&doc, &options);
    for (along, ink) in [(2.8, true), (2.95, false), (4.4, false), (4.6, true)] {
        let (sin, cos) = (std::f64::consts::PI + along / 5.0).sin_cos();
        assert_eq!(paint_covers(&scene, handle, point(5.0 * cos, 5.0 * sin)), ink, "at {along}");
    }
}

/// A plot runs the dashes of a closed spline from its seam to its seam: a
/// piece begins there and one ends there, and none is stretched. Through fit
/// points whose last is the first again the curve has a corner at the seam.
#[test]
fn a_closed_spline_has_two_ends_at_its_seam() {
    let round: Vec<_> = [(0.0, 9.0), (0.0, 13.97), (4.03, 18.0), (9.0, 18.0), (13.97, 18.0), (18.0, 13.97), (18.0, 9.0),
        (18.0, 4.03), (13.97, 0.0), (9.0, 0.0), (4.03, 0.0), (0.0, 4.03), (0.0, 9.0)]
        .iter().map(|&(x, y)| Vector3::new(x, y, 0.0)).collect();
    let mut by_controls = Spline::from_control_points(3, round);
    by_controls.knots = [0.0; 4].into_iter().chain([1.0; 3]).chain([2.0; 3]).chain([3.0; 3]).chain([4.0; 4]).collect();
    let diamond = [(0.0, 9.0), (9.0, 18.0), (18.0, 9.0), (9.0, 0.0), (0.0, 9.0)].map(|(x, y)| Vector3::new(x, y, 0.0));
    let by_points = Spline::from_fit_points(diamond.to_vec());
    for (mut spline, corner) in [(by_controls, false), (by_points, true)] {
        spline.flags.closed = true;
        spline.common.linetype = "Dashes".into();
        let mut doc = dashed_drawing();
        doc.add_entity(EntityType::Spline(Box::new(spline))).unwrap();
        let options = CompileOptions { skip_non_plot_layers: true, linetype_mode: LinetypeMode::Cut, ..Default::default() };
        let scene = compile(&doc, &options);
        let length = |stroke: &acadrust::render::Stroke| -> f64 {
            stroke.points.windows(2).map(|pair| (pair[1] - pair[0]).length()).sum()
        };
        let seam = Vector3::new(0.0, 9.0, 0.0);
        let (first, last) = (&scene.strokes[0], scene.strokes.last().unwrap());
        assert!((first.points[0] - seam).length() < 1e-6 && (last.points[last.points.len() - 1] - seam).length() < 1e-6);
        assert!((length(first) - length(last)).abs() < 1e-2, "{} and {}", length(first), length(last));
        for dash in &scene.strokes[1..scene.strokes.len() - 1] {
            assert!((length(dash) - 3.0).abs() < 1e-2, "a dash of {}", length(dash));
        }
        let out = (first.points[1] - first.points[0]).normalize();
        let back = (last.points[last.points.len() - 1] - last.points[last.points.len() - 2]).normalize();
        assert_eq!(out.dot(&back) < 0.7, corner, "directions {out:?} and {back:?}");
    }
}

/// The stored tangent of a spline through fit points is its first derivative
/// there, the length included: by the chord (here 9), its root (3) or evenly
/// (1) the control points beside the ends lie a third of it away. Without
/// tangents two points are joined straight.
#[test]
fn a_stored_tangent_counts_with_its_length() {
    let (start, end) = (Vector3::ZERO, Vector3::UNIT_X * 9.0);
    let (out, back) = (Vector3::new(1.0, 2.0, 0.0), Vector3::new(2.0, -1.0, 0.0));
    for (method, step) in [(0, 9.0), (1, 3.0), (2, 1.0)] {
        for (begin, close) in [(out, back), (Vector3::ZERO, Vector3::ZERO)] {
            let mut spline = Spline::from_fit_points(vec![start, end]);
            (spline.knot_parameterization, spline.begin_tangent, spline.end_tangent) = (method, begin, close);
            let mut doc = CadDocument::new();
            doc.add_entity(EntityType::Spline(Box::new(spline))).unwrap();
            let scene = compile(&doc, &CompileOptions::default());
            let [Curve::Cubic { p0, p1, p2, p3, .. }] = scene.strokes[0].curves[..] else { panic!("{:?}", scene.strokes[0].curves) };
            let expected = if begin == out { [out * (step / 3.0), end - back * (step / 3.0)] } else { [end / 3.0, end * (2.0 / 3.0)] };
            assert!(p0 == start && p3 == end);
            assert!((p1 - expected[0]).length() < 1e-9 && (p2 - expected[1]).length() < 1e-9, "method {method}: {p1:?} and {p2:?}, not {expected:?}");
        }
    }
}

#[test]
fn a_plot_restarts_each_tapered_segment_despite_plinegen() {
    let mut doc = dashed_drawing();
    let mut taper = LwPolyline::from_points(vec![point(0.0, 0.0), point(6.0, 0.0), point(6.0, 9.0)]);
    taper.common.linetype = "Dashes".into();
    for vertex in &mut taper.vertices[..2] {
        vertex.start_width = 1.0;
        vertex.end_width = 2.0;
    }
    let options = CompileOptions { skip_non_plot_layers: true, ..Default::default() };
    let handles = [true, false].map(|generation| {
        taper.plinegen = generation;
        doc.add_entity(EntityType::LwPolyline(taper.clone())).unwrap()
    });
    let scene = compile(&doc, &options);
    assert_eq!((0..90).map(|i| {
        let p = point(6.0, (f64::from(i) + 0.5) / 10.0);
        handles.map(|handle| paint_covers(&scene, handle, p))
    }).find(|[on, off]| on != off), None);
    assert!(paint_covers(&scene, handles[0], point(6.0, 8.9)));
    assert!(!paint_covers(&scene, handles[0], point(6.0, 4.5)));
}

#[test]
fn a_generated_closed_plot_starts_its_pattern_at_the_next_vertex() {
    let mut doc = dashed_drawing();
    let mut polyline = LwPolyline::from_points(vec![point(0.0, 0.0), point(6.0, 0.0), point(6.0, 4.0), point(0.0, 4.0)]);
    polyline.is_closed = true;
    polyline.plinegen = true;
    polyline.common.linetype = "Dashes".into();
    let handle = doc.add_entity(EntityType::LwPolyline(polyline)).unwrap();
    let options = CompileOptions { skip_non_plot_layers: true, ..Default::default() };
    let scene = compile(&doc, &options);
    let ink_on_start = |x| scene.strokes.iter().filter(|stroke| stroke.source.handle == handle)
        .flat_map(|stroke| stroke.points.windows(2)).any(|edge| {
            edge.iter().all(|p| p.y.abs() < 1e-9)
                && edge[0].x.min(edge[1].x) <= x && edge[0].x.max(edge[1].x) >= x
        });
    assert!(!ink_on_start(0.5));
    assert!(ink_on_start(3.5));
    assert!(!ink_on_start(4.5));
}

#[test]
fn restarted_wide_patterns_do_not_build_geometry_beyond_the_sheet_budget() {
    let mut doc = dashed_drawing();
    let mut polyline = LwPolyline::from_points(vec![point(0.0, 0.0), point(2_500.0, 0.0), point(2_500.0, 2_500.0),
        point(0.0, 2_500.0), point(0.0, 0.0)]);
    polyline.constant_width = 2.0;
    polyline.common.linetype = "Dashes".into();
    polyline.plinegen = false;
    doc.add_entity(EntityType::LwPolyline(polyline)).unwrap();
    let options = CompileOptions { max_vertices: Some(64), ..CompileOptions::default() };
    let legacy = compile(&doc, &options);
    let vertices = legacy.fills.iter().map(|fill| fill.triangles.len()).sum::<usize>();
    assert!(vertices <= 64, "the wide pattern allocated {vertices} vertices under a 64 vertex limit");
    assert!(matches!(compile_with(&doc, &options, &SheetOptions::default()), Err(CompileLimit::Vertices { limit: 64 })));
}

fn dashed_drawing() -> CadDocument {
    let mut doc = CadDocument::new();
    let mut pattern = LineType::new("Dashes");
    pattern.add_element(LineTypeElement::dash(3.0));
    pattern.add_element(LineTypeElement::space(2.0));
    pattern.pattern_length = 5.0;
    doc.line_types.add(pattern).unwrap();
    doc
}

#[test]
fn aligned_dashes_land_at_both_ends_of_an_open_straight_segment() {
    let mut doc = dashed_drawing();
    let mut polyline = LwPolyline::from_points(vec![point(0.0, 0.0), point(9.0, 0.0)]);
    polyline.common.linetype = "Dashes".into();
    let handle = doc.add_entity(EntityType::LwPolyline(polyline)).unwrap();
    let scene = compile(&doc, &CompileOptions { linetype_mode: LinetypeMode::Cut, ..CompileOptions::default() });
    let strokes = || scene.strokes.iter().filter(|s| s.source.handle == handle);
    assert!(strokes().any(|s| s.points.iter().any(|p| p.x.abs() < 1e-9)), "missing starting dash");
    assert!(strokes().any(|s| s.points.iter().any(|p| (p.x - 9.0).abs() < 1e-9)), "last gap reaches the end; expected an ending dash");
    assert!(!strokes().any(|s| s.points.iter().any(|p| p.x.abs() < 1e-9) && s.points.iter().any(|p| (p.x - 9.0).abs() < 1e-9)), "a continuous stroke is not an aligned dashed stroke");
}

#[test]
fn segment_aligned_polyline_dashes_restart_at_each_vertex() {
    let mut doc = dashed_drawing();
    let mut continuous = LwPolyline::from_points(vec![point(0.0, 0.0), point(6.0, 0.0), point(6.0, 9.0)]);
    continuous.common.linetype = "Dashes".into();
    continuous.plinegen = true;
    let mut restart = continuous.clone();
    restart.plinegen = false;
    let restart = doc.add_entity(EntityType::LwPolyline(restart)).unwrap();
    let continuous = doc.add_entity(EntityType::LwPolyline(continuous)).unwrap();
    let mut segment = Line::from_coords(6.0, 0.0, 0.0, 6.0, 9.0, 0.0);
    segment.common.linetype = "Dashes".into();
    let line = doc.add_entity(EntityType::Line(segment)).unwrap();
    let scene = compile(&doc, &CompileOptions {
        linetype_mode: LinetypeMode::Cut,
        ..CompileOptions::default()
    });
    let ink_at = |handle, y| scene.strokes.iter().filter(|s| s.source.handle == handle)
        .flat_map(|s| s.points.windows(2)).any(|pair| pair.iter().all(|p| (p.x - 6.0).abs() < 1e-9)
            && pair[0].y.min(pair[1].y) <= y && pair[0].y.max(pair[1].y) >= y);
    let samples = |handle| (0..90).map(|i| ink_at(handle, (f64::from(i) + 0.5) / 10.0)).collect::<Vec<_>>();
    assert_eq!(samples(restart), samples(line), "second segment did not restart its dash pattern");
    assert_ne!(samples(continuous), samples(line), "continuous pattern also restarted at the vertex");
}
