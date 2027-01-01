//! A layout plots the frame of a raster image only when the drawing's image
//! frame setting is "plotted" (RASTERVARIABLES, IMAGEFRAME = 1). Model space
//! shows the frame either way.
#![cfg(feature = "render")]

use acadrust::entities::{EntityType, RasterImage};
use acadrust::objects::{ObjectType, RasterVariables};
use acadrust::render::{compile, CompileOptions, DisplaySpace};
use acadrust::types::Vector3;
use acadrust::CadDocument;

/// The strokes drawn for an image whose frame setting is `mode`, placed on the
/// sheet or in model space.
fn frame_strokes(mode: i16, on_sheet: bool) -> usize {
    let mut doc = CadDocument::new();
    let mut settings = RasterVariables::new();
    settings.handle = doc.allocate_handle();
    settings.display_image_frame = mode;
    doc.objects
        .insert(settings.handle, ObjectType::RasterVariables(settings));
    let image = EntityType::RasterImage(Box::new(RasterImage::new("photo.png", Vector3::ZERO, 64.0, 32.0)));
    let mut options = CompileOptions::default();
    if on_sheet {
        doc.add_entity_to_layout(image, "Layout1").unwrap();
        options.space = DisplaySpace::Layout("Layout1".to_string());
    } else {
        doc.add_entity(image).unwrap();
    }
    compile(&doc, &options).strokes.len()
}

#[test]
fn a_hidden_frame_is_not_plotted() {
    assert_eq!(frame_strokes(0, true), 0);
}

#[test]
fn a_display_only_frame_is_not_plotted() {
    assert_eq!(frame_strokes(2, true), 0);
}

#[test]
fn a_plotted_frame_is_plotted() {
    assert_eq!(frame_strokes(1, true), 1);
}

#[test]
fn model_space_keeps_its_display_frames() {
    assert_eq!(frame_strokes(2, false), 1);
    assert_eq!(frame_strokes(0, false), 1);
}

/// The frame goes around the part its boundary leaves, in pixels from the
/// centre of the top left one, whether or not the image file is there.
#[test]
fn the_frame_of_a_cropped_image_goes_around_the_part_that_is_left() {
    use acadrust::entities::{ClipBoundary, ImageDisplayFlags};
    use acadrust::types::Vector2;
    let mut image = RasterImage::new("photo.png", Vector3::ZERO, 64.0, 32.0);
    image.flags |= ImageDisplayFlags::USE_CLIPPING_BOUNDARY;
    image.clipping_enabled = true;
    image.clip_boundary = ClipBoundary::rectangular(Vector2::new(-0.5, -0.5), Vector2::new(63.5, 7.5));
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::RasterImage(Box::new(image))).unwrap();
    let scene = compile(&doc, &CompileOptions::default());
    let ys: Vec<f64> = scene.strokes.iter().flat_map(|stroke| &stroke.points).map(|point| point.y).collect();
    assert_eq!(ys.iter().copied().fold(f64::INFINITY, f64::min), 24.0);
    assert_eq!(ys.iter().copied().fold(f64::NEG_INFINITY, f64::max), 32.0);
}
