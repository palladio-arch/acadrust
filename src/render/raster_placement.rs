//! Raster placement geometry and the cache for the textured-triangle path.

#[cfg(feature = "render")]
use std::collections::HashMap;
use std::sync::Arc;

use crate::entities::{ClipMode, ImageDisplayFlags, RasterImage};
use crate::types::{Transform, Vector2, Vector3};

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

/// The saved boundary counts from the center of the top left pixel, down the
/// image as in a wipeout: the whole image runs from -0.5 to its size less
/// 0.5. This is the ring counted up from the insertion point.
pub(super) fn pixel_edges(image: &RasterImage) -> Vec<Vector2> {
    let place = |point: &Vector2| Vector2::new(point.x + 0.5, image.size.y - (point.y + 0.5));
    match image.clip_boundary.vertices.as_slice() {
        [a, b] => super::clip::rectangle(place(a), place(b)),
        others => others.iter().map(place).collect(),
    }
}

/// The corners of the part of the image that its boundary can leave.
pub(super) fn shown_corners(image: &RasterImage) -> [Vector3; 4] {
    if !rasters_clip(image) || image.clip_boundary.clip_mode == ClipMode::Inside {
        return image.corners();
    }
    let Some(ring) = local_boundary(image) else { return image.corners(); };
    let (mut low, mut high) = (image.size, Vector2::ZERO);
    for point in ring {
        low = Vector2::new(low.x.min(point.x), low.y.min(point.y));
        high = Vector2::new(high.x.max(point.x), high.y.max(point.y));
    }
    let (low, high) = (
        Vector2::new(low.x.max(0.0), low.y.max(0.0)),
        Vector2::new(high.x.min(image.size.x), high.y.min(image.size.y)),
    );
    [(low.x, low.y), (high.x, low.y), (high.x, high.y), (low.x, high.y)]
        .map(|(x, y)| image.insertion_point + image.u_vector * x + image.v_vector * y)
}

pub(super) fn local_boundary(image: &RasterImage) -> Option<Vec<Vector2>> {
    let mut ring = pixel_edges(image);
    if ring.len() > 1 && ring.first() == ring.last() {
        ring.pop();
    }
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
