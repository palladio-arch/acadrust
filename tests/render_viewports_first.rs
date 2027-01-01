//! A layout set to plot paper space last puts its viewports under its own
//! objects, whatever their draw order says.
#![cfg(feature = "render")]

use acadrust::entities::{EntityType, Line, Viewport};
use acadrust::objects::ObjectType;
use acadrust::render::{compile, CompileOptions, DisplaySpace};
use acadrust::types::Vector3;
use acadrust::CadDocument;

/// Ranks of the paper's line and of the model's line seen through the window.
fn ranks(paper_last: bool, paper_written_first: bool, plot: bool) -> (u32, u32) {
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Line(Line::from_coords(-4.0, 0.0, 0.0, 4.0, 0.0, 0.0)))
        .unwrap();
    let add_paper_line = |doc: &mut CadDocument| {
        doc.add_entity_to_layout(
            EntityType::Line(Line::from_coords(-2.0, 1.0, 0.0, 2.0, 1.0, 0.0)),
            "Layout1",
        )
        .unwrap();
    };
    if paper_written_first {
        add_paper_line(&mut doc);
    }
    let mut viewport = Viewport::new();
    viewport.id = 2;
    viewport.width = 20.0;
    viewport.height = 20.0;
    viewport.view_height = 20.0;
    viewport.view_direction = Vector3::new(0.0, 0.0, 1.0);
    doc.add_entity_to_layout(EntityType::Viewport(Box::new(viewport)), "Layout1")
        .unwrap();
    if !paper_written_first {
        add_paper_line(&mut doc);
    }
    doc.objects.values_mut().for_each(|object| {
        if let ObjectType::Layout(layout) = object {
            layout.plot_flags.draw_viewports_first = paper_last;
        }
    });
    let scene = compile(
        &doc,
        &CompileOptions {
            space: DisplaySpace::Layout("Layout1".to_string()),
            skip_non_plot_layers: plot,
            ..CompileOptions::default()
        },
    );
    let rank = |y: f64| {
        scene
            .strokes
            .iter()
            .find(|s| s.points.iter().all(|p| (p.y - y).abs() < 1e-6))
            .map(|s| s.order)
            .unwrap()
    };
    (rank(1.0), rank(0.0))
}

#[test]
fn paper_objects_go_over_the_windows() {
    for paper_written_first in [true, false] {
        let (paper, model) = ranks(true, paper_written_first, true);
        assert!(paper > model, "paper {paper}, model {model}");
    }
}

#[test]
fn without_the_setting_the_plot_puts_the_windows_on_top() {
    for paper_written_first in [true, false] {
        let (paper, model) = ranks(false, paper_written_first, true);
        assert!(paper < model, "paper {paper}, model {model}");
    }
}

#[test]
fn without_the_setting_the_screen_keeps_storage_order() {
    for paper_written_first in [true, false] {
        let (paper, model) = ranks(false, paper_written_first, false);
        assert_eq!(paper < model, paper_written_first, "paper {paper}, model {model}");
    }
}
