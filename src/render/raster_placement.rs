//! Shared adjusted pixels and pixel-edge coordinates of a raster placement.

use std::collections::HashMap;
use std::sync::Arc;

use crate::entities::{ClipMode, ImageDisplayFlags, RasterImage};
use crate::types::{Transform, Vector2};

use super::{ClipBoundary, ClipSense, ClipSource, PicturePixels, PicturePlacement, RecordId, SheetResources};

#[derive(Clone, Copy)]
pub(super) enum ImageFailure {
    Missing,
    Unreadable,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Appearance {
    definition: RecordId,
    brightness: u8,
    contrast: u8,
    transparency: bool,
}

#[derive(Default)]
pub(super) struct RasterCache(HashMap<Appearance, Result<Arc<PicturePixels>, ImageFailure>>);

impl RasterCache {
    pub(super) fn pixels(
        &mut self,
        definition: RecordId,
        image: &RasterImage,
        resources: Option<&dyn SheetResources>,
    ) -> Result<Arc<PicturePixels>, ImageFailure> {
        let key = Appearance {
            definition,
            brightness: image.brightness,
            contrast: image.contrast,
            transparency: image.flags.contains(ImageDisplayFlags::TRANSPARENCY_ON),
        };
        self.0.entry(key).or_insert_with(|| {
            let resources = resources.ok_or(ImageFailure::Missing)?;
            let mut decoded = if let Some(pixels) = resources.picture_pixels(definition) {
                let length = usize::try_from(u64::from(pixels.width) * u64::from(pixels.height))
                    .ok().and_then(|area| area.checked_mul(4));
                if pixels.width == 0 || pixels.height == 0 || length != Some(pixels.rgba.len()) {
                    return Err(ImageFailure::Unreadable);
                }
                super::bitmap::RgbaImage {
                    width: pixels.width,
                    height: pixels.height,
                    pixels: pixels.rgba.clone(),
                }
            } else {
                let bytes = resources.image(definition).ok_or(ImageFailure::Missing)?;
                super::bitmap::decode(bytes).map_err(|_decode_error| ImageFailure::Unreadable)?
            };
            super::bitmap::adjust(&mut decoded, key.brightness, key.contrast, 0);
            if !key.transparency {
                for pixel in decoded.pixels.as_chunks_mut::<4>().0 {
                    pixel[3] = 255;
                }
            }
            Ok(Arc::new(PicturePixels { width: decoded.width, height: decoded.height, rgba: decoded.pixels }))
        }).clone()
    }
}

pub(super) fn rasters_clip(image: &RasterImage) -> bool {
    image.clipping_enabled
        && image.flags.contains(ImageDisplayFlags::USE_CLIPPING_BOUNDARY)
        && image.clip_boundary.vertices.len() >= 2
}

pub(super) fn local_boundary(image: &RasterImage) -> Option<std::borrow::Cow<'_, [Vector2]>> {
    let boundary = &image.clip_boundary;
    let ring = match boundary.vertices.as_slice() {
        [min, max] => std::borrow::Cow::Owned(super::clip::rectangle(*min, *max)),
        [first, .., last] if first == last => std::borrow::Cow::Borrowed(&boundary.vertices[..boundary.vertices.len() - 1]),
        others => std::borrow::Cow::Borrowed(others),
    };
    let area: f64 = ring.iter().zip(ring.iter().cycle().skip(1)).map(|(a, b)| a.x * b.y - a.y * b.x).sum();
    (ring.len() >= 3 && area.is_finite() && area.abs() > 1e-12).then_some(ring)
}

pub(super) fn entity_clip(image: &RasterImage, record: RecordId, transform: &Transform) -> Option<ClipBoundary> {
    if !rasters_clip(image) {
        return None;
    }
    let polygon = local_boundary(image)?.iter().map(|point| {
        let mapped = transform.apply(image.insertion_point + image.u_vector * point.x + image.v_vector * point.y);
        Vector2::new(mapped.x, mapped.y)
    }).collect();
    Some(ClipBoundary {
        source: ClipSource::Entity(record),
        sense: if image.clip_boundary.clip_mode == ClipMode::Inside { ClipSense::KeepOutside } else { ClipSense::KeepInside },
        polygon,
    })
}

pub(super) fn placement(
    image: &RasterImage,
    definition: RecordId,
    pixels: Arc<PicturePixels>,
    transform: &Transform,
    clips: Arc<[ClipBoundary]>,
) -> PicturePlacement {
    let origin = image.insertion_point + image.v_vector * image.size.y;
    PicturePlacement {
        order: 0,
        definition: Some(definition),
        origin: transform.apply(origin),
        pixel_x: transform.apply_rotation(image.u_vector) * (image.size.x / f64::from(pixels.width)),
        pixel_y: transform.apply_rotation(image.v_vector) * (-image.size.y / f64::from(pixels.height)),
        opacity: 1.0 - (f32::from(image.fade) / 100.0).clamp(0.0, 1.0),
        pixels,
        clips,
    }
}
