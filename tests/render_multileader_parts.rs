//! The parts a caller is given of a multileader are those it is drawn from.
#![cfg(feature = "render")]

use acadrust::entities::{Circle, EntityType, MultiLeader, TextAttachmentType};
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

/// Where the leader is extended to its text, the line goes on to the end of
/// the line of text the caller measures, a gap short of it.
#[test]
fn the_line_under_the_text_goes_by_the_measure() {
    let mut leader = leader();
    leader.extend_leader_to_text = true;
    leader.context.landing_gap = 1.0;
    leader.context.text_left_attachment = TextAttachmentType::MiddleOfTopLine;
    let mut asked = 0;
    let parts = multileader_parts(&CadDocument::new(), &leader, &mut |text| {
        asked += 1;
        assert_eq!(text.value, "NOTE");
        vec![TextLineExtent { up: 9.0, start: 30.0, end: 40.0 }, TextLineExtent { up: 5.0, start: 26.0, end: 44.0 }]
    });
    assert_eq!(asked, 1);
    let Some(EntityType::Line(line)) = parts.last() else { panic!("{parts:?}") };
    assert!((line.start - Vector3::new(23.0, 10.0, 0.0)).length() < 1e-9 && (line.end - Vector3::new(29.0, 10.0, 0.0)).length() < 1e-9, "{line:?}");
    assert_eq!((line.common.color, line.common.line_weight), (Color::Index(5), LineWeight::from_value(50)));
}
