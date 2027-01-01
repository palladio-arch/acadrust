#![cfg(feature = "render")]

use acadrust::entities::EntityType;
use acadrust::objects::ObjectType;
use acadrust::render::{compile, CompileOptions, DisplaySpace};
use acadrust::types::Handle;
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::DwgReader;

#[test]
fn down_saved_annotative_text_does_not_show_without_the_windows_scale() {
    let mut doc = DwgReader::from_file("tests/fixtures/issue1583/annotative-mixed-2007.dwg")
        .unwrap().read().unwrap();
    let text = Handle::new(0x2EE);
    let windows: Vec<_> = doc.entities().filter_map(|entity| {
        let EntityType::Viewport(viewport) = entity else { return None };
        if viewport.id == 1 || viewport.height <= 0.0 {
            return None;
        }
        let scale = doc.viewport_annotation_scale(viewport.common.handle)
            .and_then(|handle| match doc.objects.get(&handle) {
                Some(ObjectType::Scale(scale)) => Some(scale.drawing_units / scale.paper_units),
                _ => None,
            })
            .unwrap_or(viewport.view_height / viewport.height);
        let layout = doc.objects.values().find_map(|object| match object {
            ObjectType::Layout(layout) if layout.block_record == viewport.common.owner_handle => Some((layout.handle, layout.name.clone())),
            _ => None,
        })?;
        Some((viewport.common.handle, scale, layout))
    }).collect();
    for (scale, expected) in [(20.0, true), (50.0, true), (100.0, true), (10.0, false)] {
        let (window, _, (layout_handle, layout)) = windows.iter().find(|(_, ratio, _)| (ratio - scale).abs() < 1e-6)
            .unwrap_or_else(|| panic!("fixture has no 1:{scale} viewport: {windows:?}"));
        let mut flag = ExtendedDataRecord::new("AcadAnnoAV");
        flag.add_value(XDataValue::Integer16(0));
        doc.set_object_xdata_record(*layout_handle, flag);
        for (handle, _, _) in &windows {
            let Some(EntityType::Viewport(viewport)) = doc.get_entity_mut(*handle) else {
                panic!("expected viewport {handle:?}");
            };
            viewport.status.is_off = handle != window;
        }
        let scene = compile(&doc, &CompileOptions {
            space: DisplaySpace::Layout(layout.clone()),
            ..CompileOptions::default()
        });
        let drawn = scene.strokes.iter().any(|s| s.source.handle == text)
            || scene.glyphs.iter().any(|g| g.source.handle == text);
        assert_eq!(drawn, expected, "annotative text in the 1:{scale} viewport");
    }
}
