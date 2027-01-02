//! The parts a caller is given of a multileader are those it is drawn from.
#![cfg(feature = "render")]

use acadrust::entities::{Circle, EntityType, MultiLeader, MultiLeaderPathType, TextAttachmentType};
use acadrust::render::{compile, multileader_parts, CompileOptions, TextLineExtent};
use acadrust::tables::{BlockRecord, TextStyle};
use acadrust::types::{Color, LineWeight, Vector3};
use acadrust::CadDocument;

fn leader() -> MultiLeader {
    let mut leader = MultiLeader::with_text("NOTE", Vector3::new(24.0, 11.0, 0.0), vec![Vector3::ZERO, Vector3::new(15.0, 10.0, 0.0)]);
    leader.common.color = Color::Index(1);
    (leader.line_color, leader.line_weight) = (Color::Index(5), LineWeight::from_value(50));
    leader.context.text_color = Color::Index(3);
    (leader.context.arrowhead_size, leader.context.text_height) = (2.0, 2.5);
    let root = &mut leader.context.leader_roots[0];
    (root.connection_point, root.direction, root.landing_distance) = (Vector3::new(20.0, 10.0, 0.0), Vector3::UNIT_X, 3.0);
    leader
}

#[test]
fn a_multileader_draws_as_its_parts_do() {
    let mut doc = CadDocument::new();
    doc.header.lineweight_display = true;
    let mut notes = TextStyle::new("NOTES");
    (notes.handle, notes.width_factor) = (doc.allocate_handle(), 0.5);
    let notes_handle = notes.handle;
    doc.text_styles.add(notes).unwrap();
    let mut record = BlockRecord::new("BALLOON");
    record.handle = doc.allocate_handle();
    let balloon = record.handle;
    doc.block_records.add(record).unwrap();
    let mut circle = Circle::from_center_radius(Vector3::ZERO, 2.0);
    circle.common.owner_handle = balloon;
    doc.add_entity(EntityType::Circle(circle)).unwrap();

    let mut with_text = leader();
    with_text.context.text_style_handle = Some(notes_handle);
    with_text.context.background_mask_fill_on = true;
    (with_text.context.background_fill_color, with_text.context.background_scale_factor) = (Color::Index(4), 1.5);
    let mut with_block = leader();
    with_block.set_block_content(balloon, Vector3::new(25.0, 10.0, 0.0));
    with_block.block_content_color = Color::Index(6);
    with_block.context.has_text_contents = false;

    for (leader, last) in [(with_text, "MTEXT"), (with_block, "INSERT")] {
        let parts = multileader_parts(&doc, &leader, &mut |_| panic!("no line goes on under the text"));
        assert!(matches!(parts[..], [EntityType::Solid(_), EntityType::Line(_), EntityType::Line(_), EntityType::Line(_), _]), "{parts:?}");
        match &parts[4] {
            EntityType::MText(text) => {
                assert_eq!((last, &*text.style, text.common.color, text.background_color), ("MTEXT", "NOTES", Color::Index(3), Color::Index(4)));
            }
            EntityType::Insert(insert) => assert_eq!((last, insert.block_name.as_str(), insert.common.color), ("INSERT", "BALLOON", Color::Index(6))),
            other => panic!("{other:?}"),
        }
        let drawn = |entities: Vec<EntityType>| {
            let mut doc = doc.clone();
            for entity in entities {
                doc.add_entity(entity).unwrap();
            }
            let scene = compile(&doc, &CompileOptions::default());
            let strokes: Vec<_> = scene.strokes.iter().map(|s| (s.points.clone(), s.curves.clone(), s.style.rgb, s.style.lineweight_mm)).collect();
            let fills: Vec<_> = scene.fills.iter().map(|f| (f.triangles.clone(), f.style.rgb)).collect();
            (strokes, fills)
        };
        let whole = drawn(vec![EntityType::MultiLeader(Box::new(leader))]);
        assert!(!whole.0.is_empty() && !whole.1.is_empty());
        assert_eq!(whole, drawn(parts), "{last}");
    }
}

/// Two lines of text: the lower one begins further left and is longer.
fn boxes() -> Vec<TextLineExtent> {
    vec![
        TextLineExtent { up: 9.0, start: 30.0, end: 40.0, bottom: 8.5, top: 11.5 },
        TextLineExtent { up: 5.0, start: 26.0, end: 44.0, bottom: 4.0, top: 7.5 },
    ]
}

/// What goes on under the text goes by the boxes of its lines: to the near
/// end of the attached line, a gap short of it, where the leader is extended
/// to the text; and to the far end of the longest line for the attachments 6
/// and 8. With 8 each line of the text is underlined as well, with 7 nothing.
#[test]
fn the_line_under_the_text_goes_by_the_measure() {
    use TextAttachmentType as At;
    for (attached, extended, end, value) in [
        (At::MiddleOfTopLine, true, Some(29.0), "NOTE"),
        (At::MiddleOfTopLine, false, None, "NOTE"),
        (At::BottomOfTopLineUnderlineBottomLine, false, Some(44.0), "NOTE"),
        (At::BottomOfTopLineUnderlineTopLine, false, None, "NOTE"),
        (At::BottomOfTopLineUnderlineAll, false, Some(44.0), "\\LNOTE"),
    ] {
        let mut doc = CadDocument::new();
        let mut notes = TextStyle::new("NOTES");
        notes.handle = doc.allocate_handle();
        let mut leader = leader();
        leader.extend_leader_to_text = extended;
        (leader.context.landing_gap, leader.context.text_left_attachment) = (1.0, attached);
        leader.context.text_style_handle = Some(notes.handle);
        doc.text_styles.add(notes).unwrap();
        let parts = multileader_parts(&doc, &leader, &mut |text| {
            assert_eq!((&*text.value, &*text.style), ("NOTE", "NOTES"), "measured as it is drawn");
            boxes()
        });
        let text = parts.iter().find_map(|part| if let EntityType::MText(text) = part { Some(&*text.value) } else { None });
        assert_eq!(text, Some(value), "{attached:?}");
        let under = match parts.last() {
            Some(EntityType::Line(line)) => {
                assert!((line.start - Vector3::new(23.0, 10.0, 0.0)).length() < 1e-9 && (line.end.y - 10.0).abs() < 1e-9, "{line:?}");
                assert_eq!((line.common.color, line.common.line_weight), (Color::Index(5), LineWeight::from_value(50)));
                Some(line.end.x)
            }
            _ => None,
        };
        assert_eq!(under.map(|x| (x * 1e6).round() / 1e6), end, "{attached:?}");
    }
}

/// The frame of the text is its box and a landing gap on each side, drawn as
/// the leader is.
#[test]
fn the_frame_goes_round_the_text() {
    let mut leader = leader();
    leader.text_frame = true;
    leader.context.landing_gap = 1.5;
    let parts = multileader_parts(&CadDocument::new(), &leader, &mut |_| boxes());
    let Some(EntityType::LwPolyline(frame)) = parts.last() else { panic!("{parts:?}") };
    let corners: Vec<_> = frame.vertices.iter().map(|vertex| (vertex.location.x, vertex.location.y)).collect();
    assert_eq!((corners, frame.is_closed), (vec![(24.5, 2.5), (45.5, 2.5), (45.5, 13.0), (24.5, 13.0)], true));
    assert_eq!((frame.common.color, frame.common.line_weight), (Color::Index(5), LineWeight::from_value(50)));
}

/// A leader line has its arrowhead where its first stretch is at least twice
/// as long; elsewhere the line runs to the point.
#[test]
fn an_arrowhead_needs_twice_its_length() {
    for (length, has) in [(7.9, false), (8.0, true)] {
        let mut leader = leader();
        leader.context.arrowhead_size = 4.0;
        leader.context.leader_roots[0].lines[0].points = vec![Vector3::ZERO, Vector3::new(0.0, length, 0.0)];
        let parts = multileader_parts(&CadDocument::new(), &leader, &mut |_| Vec::new());
        assert_eq!(matches!(parts[0], EntityType::Solid(_)), has, "first stretch of {length}");
        let Some(EntityType::Line(shaft)) = parts.iter().find(|part| matches!(part, EntityType::Line(_))) else { panic!("{parts:?}") };
        assert_eq!(shaft.start.y, if has { 4.0 } else { 0.0 });
    }
}

/// The linetype of the leader, or that of one of its lines, goes before the
/// object's; ByBlock is the object's. The letters keep the object's.
#[test]
fn a_leader_line_has_a_linetype_of_its_own() {
    use acadrust::entities::LeaderLinePropertyOverrideFlags as Own;
    let mut doc = CadDocument::new();
    let mut handles = Vec::new();
    for name in ["LONG", "SHORT"] {
        let mut linetype = acadrust::tables::LineType::new(name);
        linetype.handle = doc.allocate_handle();
        handles.push(linetype.handle);
        doc.line_types.add(linetype).unwrap();
    }
    let by_block = doc.header.byblock_linetype_handle;
    for (own, line, shaft, landing) in [
        (None, None, "OBJECT", "OBJECT"), (Some(by_block), None, "OBJECT", "OBJECT"),
        (Some(handles[0]), None, "LONG", "LONG"), (Some(handles[0]), Some(handles[1]), "SHORT", "LONG"),
    ] {
        let mut leader = leader();
        leader.common.linetype = "OBJECT".into();
        leader.line_type_handle = own;
        if line.is_some() {
            let only = &mut leader.context.leader_roots[0].lines[0];
            (only.line_type_handle, only.override_flags) = (line, Own::LINE_TYPE);
        }
        let parts = multileader_parts(&doc, &leader, &mut |_| Vec::new());
        let linetypes: Vec<_> = parts.iter().skip(1).map(|part| &*part.common().linetype).collect();
        assert_eq!(linetypes, [shaft, shaft, landing, "OBJECT"]);
    }
}

/// A curved leader has no landing. It goes through its corners by their
/// distances, out along its first stretch and level into the text.
#[test]
fn a_curved_leader_ends_level_without_a_landing() {
    let mut leader = leader();
    leader.path_type = MultiLeaderPathType::Spline;
    leader.context.arrowhead_size = 0.0;
    leader.context.leader_roots[0].lines[0].points = vec![Vector3::ZERO, Vector3::new(0.0, 10.0, 0.0)];
    let parts = multileader_parts(&CadDocument::new(), &leader, &mut |_| Vec::new());
    let [EntityType::Spline(curve), EntityType::MText(_)] = &parts[..] else { panic!("{parts:?}") };
    // The stretches are 10 and 23 long; a third of each leads off the ends.
    let (first, last) = (curve.control_points[1], curve.control_points[curve.control_points.len() - 2]);
    assert!((first - Vector3::new(0.0, 10.0 / 3.0, 0.0)).length() < 1e-9, "{first:?}");
    assert!((last - Vector3::new(23.0 - 23.0 / 3.0, 10.0, 0.0)).length() < 1e-9, "{last:?}");
    assert_eq!((curve.control_points.len(), curve.knots[4]), (5, 10.0));
}
