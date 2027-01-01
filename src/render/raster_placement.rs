//! Raster placement geometry and the cache for the textured-triangle path.

#[cfg(feature = "render")]
use std::collections::HashMap;
use std::sync::Arc;

use crate::entities::{ClipMode, ImageDisplayFlags, RasterImage};
use crate::types::{Transform, Vector2};

use super::{ClipBoundary, ClipSense, ClipSource, PictureAppearance, PicturePlacement, RecordId};
#[cfg(feature = "render")]
use super::{bitmap::RgbaImage, SheetResources};

#[cfg(feature = "render")]
#[derive(Clone, Copy)]
pub(super) enum ImageFailure {
    Missing,
    Unreadable,
}

#[cfg(feature = "render")]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct AppearanceKey {
    definition: RecordId,
    brightness: u8,
    contrast: u8,
    transparency: bool,
}

#[cfg(feature = "render")]
#[derive(Default)]
pub(super) struct RasterCache(HashMap<AppearanceKey, Result<RgbaImage, ImageFailure>>);

#[cfg(feature = "render")]
impl RasterCache {
    pub(super) fn pixels(
        &mut self,
        definition: RecordId,
        appearance: PictureAppearance,
        resources: Option<&dyn SheetResources>,
    ) -> Result<RgbaImage, ImageFailure> {
        let key = AppearanceKey {
            definition,
            brightness: appearance.brightness,
            contrast: appearance.contrast,
            transparency: appearance.transparency,
        };
        self.0.entry(key).or_insert_with(|| {
            let bytes = resources.and_then(|resources| resources.image(definition)).ok_or(ImageFailure::Missing)?;
            let mut decoded = super::bitmap::decode(bytes).map_err(|_decode_error| ImageFailure::Unreadable)?;
            appearance.apply(decoded.pixels.as_chunks_mut::<4>().0);
            Ok(decoded)
        }).clone()
    }
}

pub(super) fn appearance(image: &RasterImage) -> PictureAppearance {
    PictureAppearance {
        brightness: image.brightness,
        contrast: image.contrast,
        fade: image.fade,
        transparency: image.flags.contains(ImageDisplayFlags::TRANSPARENCY_ON),
        background: [255; 3],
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
    definition: Option<RecordId>,
    transform: &Transform,
    clips: Arc<[ClipBoundary]>,
) -> PicturePlacement {
    let origin = image.insertion_point + image.v_vector * image.size.y;
    PicturePlacement {
        order: 0,
        definition,
        origin: transform.apply(origin),
        axis_x: transform.apply_rotation(image.u_vector * image.size.x),
        axis_y: transform.apply_rotation(image.v_vector * -image.size.y),
        size: image.size,
        appearance: appearance(image),
        clips,
    }
}
