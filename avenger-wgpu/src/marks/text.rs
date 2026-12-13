use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Weak};

use avenger_common::{
    canvas::CanvasDimensions,
    types::{PathTransform, TextAlign, TextBaseline},
};
use avenger_scenegraph::marks::text::text_origin;
use avenger_typst_label::{Label, LabelEngine, TextRasterKey};
use etagere::euclid::{Angle, Point2D, Vector2D};
use image::{DynamicImage, GenericImage, GenericImageView, RgbaImage};
use wgpu::Extent3d;

use crate::{
    error::AvengerWgpuError,
    marks::multi::{MultiVertex, TEXT_TEXTURE_CODE, TEXT_TEXTURE_NEAREST_CODE},
};

const DEFAULT_TEXT_ATLAS_EDGE: u32 = 1024;

/// A tile of a label's raster in the text atlas: where it starts in the raster's image and its
/// size, in pixels, and its corners in the atlas, in texture coordinates.
#[derive(Clone, Copy)]
struct PlacedTile {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    tex_coords: [f32; 4],
}

/// A copy into the page, in integer pixels. The border around it stays transparent.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Placement {
    source: [u32; 4],
    destination: [u32; 2],
}

impl Placement {
    fn copy(self, image: &RgbaImage, page: &mut RgbaImage) {
        let [x, y, width, height] = self.source;
        let [left, top] = self.destination;
        page.copy_from(&*image.view(x, y, width, height), left, top)
            .expect("a text tile fits its atlas allocation");
    }
}

/// Defer the first page's pixels until we know whether the GPU already has them.
/// After a spill, copy eagerly so we don't keep every page's source images alive.
#[derive(Clone)]
enum Pages {
    Pending(Vec<(Placement, Arc<RgbaImage>)>),
    Pixels(Vec<DynamicImage>),
}

impl Pages {
    fn index(&self) -> usize {
        match self {
            Self::Pending(_) => 0,
            Self::Pixels(pages) => pages.len() - 1,
        }
    }

    fn images(&self, extent: Extent3d) -> Cow<'_, [DynamicImage]> {
        match self {
            Self::Pending(copies) => {
                let mut page = RgbaImage::new(extent.width, extent.height);
                for (placement, image) in copies {
                    placement.copy(image, &mut page);
                }
                Cow::Owned(vec![DynamicImage::ImageRgba8(page)])
            }
            Self::Pixels(pages) => Cow::Borrowed(pages),
        }
    }

    fn spill(&mut self, extent: Extent3d) {
        let next = DynamicImage::new_rgba8(extent.width, extent.height);
        match self {
            Self::Pending(_) => {
                let mut pages = self.images(extent).into_owned();
                pages.push(next);
                *self = Self::Pixels(pages);
            }
            Self::Pixels(pages) => pages.push(next),
        }
    }
}

/// The one page that a renderer uploaded, without keeping the label engine's pixels alive.
/// TextRasterKey alone doesn't identify the fonts or formatting providers across engines.
pub(crate) struct UploadedTextPage {
    extent: Extent3d,
    copies: Vec<(Placement, Weak<RgbaImage>)>,
}

impl UploadedTextPage {
    pub(crate) fn matches(&self, builder: &TextAtlasBuilder) -> bool {
        let Pages::Pending(copies) = &builder.pages else {
            return false;
        };
        self.extent == builder.upload_extent()
            && self.copies.len() == copies.len()
            && self
                .copies
                .iter()
                .zip(copies)
                .all(|((old, held), (new, image))| {
                    old == new
                        && held
                            .upgrade()
                            .is_some_and(|source| Arc::ptr_eq(&source, image))
                })
    }
}

#[derive(Clone)]
pub struct TextAtlasBuilder {
    extent: Extent3d,
    pages: Pages,
    /// The tiles of the rasters on the current atlas page.
    next_cache: HashMap<TextRasterKey, Vec<PlacedTile>>,
    allocator: Option<etagere::AtlasAllocator>,
}

impl Default for TextAtlasBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl TextAtlasBuilder {
    pub fn new() -> Self {
        Self {
            extent: Extent3d::default(),
            pages: Pages::Pending(Vec::new()),
            next_cache: Default::default(),
            allocator: None,
        }
    }

    /// Empties the atlas for a new scene.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn register_text(
        &mut self,
        text: TextInstance,
        dimensions: CanvasDimensions,
        text_engine: &LabelEngine,
    ) -> Result<Vec<TextAtlasRegistration>, AvengerWgpuError> {
        // Public build() uses the full extent after any registration. Only a
        // raster with pixels needs the allocator or a full-size GPU texture.
        if self.extent == Extent3d::default() {
            let limits = wgpu::Limits::downlevel_webgl2_defaults();
            self.extent = Extent3d {
                width: limits.max_texture_dimension_1d.min(DEFAULT_TEXT_ATLAS_EDGE),
                height: limits.max_texture_dimension_2d.min(DEFAULT_TEXT_ATLAS_EDGE),
                depth_or_array_layers: 1,
            };
        }

        let raster = text_engine.raster(&text.label, dimensions.scale)?;
        let position = text.position;
        let [box_left, box_top] = text_origin(&raster.bounds, position, text.align, text.baseline);
        let quad = TileQuad {
            scale: dimensions.scale,
            box_left,
            box_top,
            raster_x: raster.x,
            raster_y: raster.y,
            physical_x: (raster.x * dimensions.scale).round(),
            angle: text.angle,
            rotation: if text.angle != 0.0 {
                PathTransform::translation(-position[0], -position[1])
                    .then_rotate(Angle::degrees(text.angle))
                    .then_translate(Vector2D::new(position[0], position[1]))
            } else {
                PathTransform::identity()
            },
            texture_code: if text.use_nearest_filter {
                TEXT_TEXTURE_NEAREST_CODE
            } else {
                TEXT_TEXTURE_CODE
            },
        };

        let mut registrations: Vec<TextAtlasRegistration> = Vec::new();
        let mut verts: Vec<MultiVertex> = Vec::new();
        let mut indices: Vec<u32> = Vec::new();
        if let Some(tiles) = self.next_cache.get(&raster.key) {
            // The raster is on the current atlas page already.
            for tile in tiles {
                quad.push(&mut verts, &mut indices, tile);
            }
        } else if let Some(image) = &raster.image {
            let size = etagere::Size::new(self.extent.width as i32, self.extent.height as i32);
            let allocator = self
                .allocator
                .get_or_insert_with(|| etagere::AtlasAllocator::new(size));
            // A raster wider or taller than an atlas page, less its one pixel border on each
            // side, splits into tiles, each with its own allocation and quad.
            let max_tile_width = self.extent.width.saturating_sub(2).max(1);
            let max_tile_height = self.extent.height.saturating_sub(2).max(1);
            let mut tiles: Vec<PlacedTile> = Vec::new();
            let mut spans_pages = false;
            let mut tile_y = 0u32;
            while tile_y < image.height() {
                let tile_height = max_tile_height.min(image.height() - tile_y);
                let mut tile_x = 0u32;
                while tile_x < image.width() {
                    let tile_width = max_tile_width.min(image.width() - tile_x);
                    let alloc_size =
                        etagere::Size::new((tile_width + 2) as i32, (tile_height + 2) as i32);
                    let allocation = match allocator.allocate(alloc_size) {
                        Some(allocation) => allocation,
                        None => {
                            // The page is full: commit its quads and start a new page.
                            registrations.push(TextAtlasRegistration {
                                atlas_index: self.pages.index(),
                                verts: std::mem::take(&mut verts),
                                indices: std::mem::take(&mut indices),
                            });
                            self.pages.spill(self.extent);
                            self.next_cache.clear();
                            *allocator = etagere::AtlasAllocator::new(size);
                            // Tiles already placed stay on the previous page, so the raster
                            // can't be cached against the new one.
                            spans_pages = !tiles.is_empty();
                            allocator.allocate(alloc_size).ok_or_else(|| {
                                AvengerWgpuError::ImageAllocationError(
                                    "Failed to allocate space for text raster entry".to_string(),
                                )
                            })?
                        }
                    };

                    // The tile starts a pixel in from its allocation's corner, so that linear
                    // filtering doesn't blend it with its neighbors.
                    let corner = allocation.rectangle.min;
                    let (atlas_x0, atlas_y0) = (corner.x as u32 + 1, corner.y as u32 + 1);
                    let placement = Placement {
                        source: [tile_x, tile_y, tile_width, tile_height],
                        destination: [atlas_x0, atlas_y0],
                    };
                    match &mut self.pages {
                        Pages::Pending(copies) => copies.push((placement, image.clone())),
                        Pages::Pixels(pages) => {
                            let page = pages
                                .last_mut()
                                .and_then(DynamicImage::as_mut_rgba8)
                                .expect("a spilled text atlas has a current RGBA page");
                            placement.copy(image, page);
                        }
                    }
                    let (width, height) = (self.extent.width as f32, self.extent.height as f32);
                    let tile = PlacedTile {
                        x: tile_x,
                        y: tile_y,
                        width: tile_width,
                        height: tile_height,
                        tex_coords: [
                            atlas_x0 as f32 / width,
                            atlas_y0 as f32 / height,
                            (atlas_x0 + tile_width) as f32 / width,
                            (atlas_y0 + tile_height) as f32 / height,
                        ],
                    };
                    // The quad goes in now, with the page that holds its tile, even if a later
                    // tile starts a new page.
                    quad.push(&mut verts, &mut indices, &tile);
                    tiles.push(tile);
                    tile_x += tile_width;
                }
                tile_y += tile_height;
            }
            if !spans_pages {
                self.next_cache.insert(raster.key.clone(), tiles);
            }
        }
        registrations.push(TextAtlasRegistration {
            atlas_index: self.pages.index(),
            verts,
            indices,
        });
        Ok(registrations)
    }

    pub fn build(&self) -> (Extent3d, Vec<DynamicImage>) {
        (self.extent, self.pages.images(self.extent).into_owned())
    }

    pub(crate) fn is_empty(&self) -> bool {
        matches!(&self.pages, Pages::Pending(copies) if copies.is_empty())
    }

    // Even a draw without text binds texture zero. Empty labels need only the placeholder.
    fn upload_extent(&self) -> Extent3d {
        if self.is_empty() {
            Extent3d::default()
        } else {
            self.extent
        }
    }

    pub(crate) fn build_for_upload(
        &self,
    ) -> (Extent3d, Cow<'_, [DynamicImage]>, Option<UploadedTextPage>) {
        let extent = self.upload_extent();
        let page = match &self.pages {
            Pages::Pending(copies) => Some(UploadedTextPage {
                extent,
                copies: copies
                    .iter()
                    .map(|(place, image)| (*place, Arc::downgrade(image)))
                    .collect(),
            }),
            Pages::Pixels(_) => None,
        };
        (extent, self.pages.images(extent), page)
    }
}

/// Where a label's raster tiles go on the canvas: the label's box, the raster's offset in it, and
/// the label's rotation about its position.
struct TileQuad {
    scale: f32,
    box_left: f32,
    box_top: f32,
    raster_x: f32,
    raster_y: f32,
    /// The raster's left edge, on a pixel.
    physical_x: f32,
    angle: f32,
    rotation: PathTransform,
    texture_code: f32,
}

impl TileQuad {
    /// Pushes the quad of one tile: four vertices and six indices. An unrotated label's tiles
    /// start on pixels.
    fn push(&self, verts: &mut Vec<MultiVertex>, indices: &mut Vec<u32>, tile: &PlacedTile) {
        let x0 = if self.angle == 0.0 {
            (self.physical_x + tile.x as f32) / self.scale + self.box_left
        } else {
            self.raster_x + tile.x as f32 / self.scale + self.box_left
        };
        let y0 = self.raster_y + tile.y as f32 / self.scale + self.box_top;
        let x1 = x0 + tile.width as f32 / self.scale;
        let y1 = y0 + tile.height as f32 / self.scale;
        let corner = |x, y| self.rotation.transform_point(Point2D::new(x, y)).to_array();
        let (top_left, bottom_right) = (corner(x0, y0), corner(x1, y1));
        let [tex_x0, tex_y0, tex_x1, tex_y1] = tile.tex_coords;
        let offset = verts.len() as u32;
        for (position, tex_x, tex_y) in [
            (top_left, tex_x0, tex_y0),
            (corner(x0, y1), tex_x0, tex_y1),
            (bottom_right, tex_x1, tex_y1),
            (corner(x1, y0), tex_x1, tex_y0),
        ] {
            verts.push(MultiVertex {
                position,
                color: [self.texture_code, tex_x, tex_y, 0.0],
                top_left,
                bottom_right,
                pattern: 0,
            });
        }
        indices.extend([
            offset,
            offset + 1,
            offset + 2,
            offset,
            offset + 2,
            offset + 3,
        ]);
    }
}

#[derive(Clone)]
pub struct TextAtlasRegistration {
    pub atlas_index: usize,
    pub verts: Vec<MultiVertex>,
    pub indices: Vec<u32>,
}

/// A label to draw: what it shows, and where.
#[derive(Clone, Debug)]
pub struct TextInstance<'a> {
    pub label: Label<'a>,
    /// The position that `align` and `baseline` anchor, before rotation.
    pub position: [f32; 2],
    pub align: TextAlign,
    pub baseline: TextBaseline,
    /// The rotation about the position, in degrees.
    pub angle: f32,
    /// Whether to sample the raster without smoothing, which keeps axis-aligned text sharp.
    pub use_nearest_filter: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use avenger_common::types::TextSyntaxMode;
    use avenger_scenegraph::marks::text::text_label;
    use avenger_typst_label::bundled_label_engine;

    #[test]
    fn text_atlas_spill_keeps_the_pending_page_and_every_later_tile() {
        let engine = bundled_label_engine();
        let dimensions = CanvasDimensions {
            size: [600.0, 40.0],
            scale: 1.0,
        };
        let mut builder = TextAtlasBuilder {
            extent: Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            },
            ..Default::default()
        };
        let instance = |text| TextInstance {
            label: text_label(text, TextSyntaxMode::Plain, Default::default()),
            position: [0.0, 0.0],
            align: TextAlign::Left,
            baseline: TextBaseline::Top,
            angle: 0.0,
            use_nearest_filter: true,
        };
        builder
            .register_text(instance(""), dimensions, &engine)
            .unwrap();
        assert!(builder.allocator.is_none());
        assert_eq!(builder.build_for_upload().0, Extent3d::default());

        builder
            .register_text(instance("A"), dimensions, &engine)
            .unwrap();
        let (_, first) = builder.build();
        let wide = "W".repeat(64);
        let label = instance(&wide);
        let source = engine.raster(&label.label, 1.0).unwrap().image.unwrap();
        let registrations = builder.register_text(label, dimensions, &engine).unwrap();
        let (_, pages, spilled) = builder.build_for_upload();
        assert!(pages.len() > 1 && spilled.is_none());
        assert!(matches!(pages, Cow::Borrowed(_)));
        assert!(first[0]
            .pixels()
            .filter(|(_, _, p)| p[3] != 0)
            .all(|(x, y, p)| pages[0].get_pixel(x, y) == p));
        let mut offset = 0;
        for registration in registrations {
            let page = &pages[registration.atlas_index];
            for quad in registration.verts.chunks_exact(4) {
                let x = (quad[0].color[1] * 64.0) as u32;
                let y = (quad[0].color[2] * 64.0) as u32;
                let width = (quad[2].color[1] * 64.0) as u32 - x;
                assert_eq!(page.get_pixel(x - 1, y)[3], 0);
                assert_eq!(
                    page.view(x, y, width, source.height()).to_image(),
                    source.view(offset, 0, width, source.height()).to_image()
                );
                offset += width;
            }
        }
        assert_eq!(offset, source.width());
    }
}
