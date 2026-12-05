use std::{collections::BTreeMap, sync::Arc};

use astynomux_client::{GRAPHIC_CELL_HEIGHT, GRAPHIC_CELL_WIDTH, GraphicImage, Grid, Placement};
use gpui::{
    App, Bounds, ContentMask, ElementId, Entity, Pixels, Point, RenderImage, Size, Window, point,
    size,
};
use image::{Frame, RgbaImage};

// GPUI samples linearly up to the edges of its packed atlas tiles. Extrude a
// texel around the image so magnification cannot sample a neighboring sprite.
fn raster(image: &GraphicImage) -> RenderImage {
    let width = image.width + 2;
    let height = image.height + 2;
    let stride = width as usize * 4;
    let mut bytes = Vec::with_capacity(stride * height as usize);
    for row in image.rgba.chunks_exact(image.width as usize * 4) {
        let first = bytes.is_empty();
        bytes.extend_from_slice(&[row[2], row[1], row[0], row[3]]);
        for p in row.chunks_exact(4) {
            // RenderImage wants straight-alpha BGRA, not RGBA or premultiplied ARGB.
            bytes.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
        bytes.extend_from_within(bytes.len() - 4..);
        if first {
            bytes.extend_from_within(..stride);
        }
    }
    bytes.extend_from_within(bytes.len() - stride..);
    let pixels = RgbaImage::from_raw(width, height, bytes).expect("validated image dimensions");
    RenderImage::new([Frame::new(pixels)])
}

type Rasters = BTreeMap<(u64, u64), Arc<RenderImage>>;

pub(super) struct Pictures<'g> {
    grid: &'g Grid,
    viewport: ImageViewport,
    rasters: Option<Entity<Rasters>>,
}

impl<'g> Pictures<'g> {
    pub(super) fn new(
        grid: &'g Grid,
        viewport: ImageViewport,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        // Keyed element state exists only in consecutive draws of *this pane*.
        // A hidden, closed, unavailable, or cleared canvas retires its atlas,
        // even if the pane's coalesced watch task is waiting for another paint.
        let rasters = (!grid.placements.is_empty() && !viewport.clip.is_empty()).then(|| {
            let key = ElementId::View(window.current_view());
            let state = window.use_keyed_state(key, cx, |_, cx| {
                cx.on_release(|rasters: &mut Rasters, cx| {
                    for (_, image) in std::mem::take(rasters) {
                        cx.drop_image(image, None);
                    }
                })
                .detach();
                Rasters::new()
            });
            state.update(cx, |rasters, cx| {
                rasters.retain(|&(generation, id), image| {
                    let keep = grid.generation == generation && grid.images.contains_key(&id);
                    if !keep {
                        cx.drop_image(image.clone(), Some(window));
                    }
                    keep
                });
            });
            state
        });
        Self {
            grid,
            viewport,
            rasters,
        }
    }

    pub(super) fn paint(&self, layer: &[Placement], window: &mut Window, cx: &mut App) {
        if layer.is_empty() {
            return;
        }
        let Some(rasters) = &self.rasters else { return };
        rasters.update(cx, |rasters, _| {
            for p in layer {
                let image = &self.grid.images[&p.image];
                let Some((full, clip)) = self.viewport.bounds(p, image.width, image.height) else {
                    continue;
                };
                let tile = rasters
                    .entry((self.grid.generation, p.image))
                    .or_insert_with(|| Arc::new(raster(image)));
                window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                    let _ = window.paint_image(full, Default::default(), tile.clone(), 0, false);
                });
            }
        });
    }
}

pub(super) struct ImageViewport {
    pub origin: Point<Pixels>,
    pub cell: Size<Pixels>,
    pub history_offset: u64,
    pub clip: Bounds<Pixels>,
}

impl ImageViewport {
    fn bounds(
        &self,
        p: &Placement,
        width: u32,
        height: u32,
    ) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
        // Subtract absolute history IDs before projecting into floating point.
        let row = self.history_offset as i64 + i64::from(p.row);
        let base = self.origin
            + point(
                self.cell.width * f32::from(p.col),
                self.cell.height * row as f32,
            );
        let [x, y, w, h] = p.destination;
        let unit_x = self.cell.width / GRAPHIC_CELL_WIDTH as f32;
        let unit_y = self.cell.height / GRAPHIC_CELL_HEIGHT as f32;
        let dest = Bounds::new(
            base + point(unit_x * x as f32, unit_y * y as f32),
            size(unit_x * w as f32, unit_y * h as f32),
        );
        let clip = dest.intersect(&self.clip);
        if clip.is_empty() {
            return None;
        }

        // The native API paints a whole sprite. Map its selected source rect
        // onto dest, then mask to dest and the visible grid. Different crops
        // and zoom levels all share the same CPU raster and GPU atlas tile.
        let [sx, sy, sw, sh] = p.source;
        let kx = dest.size.width / sw as f32;
        let ky = dest.size.height / sh as f32;
        let full = Bounds::new(
            dest.origin - point(kx * (sx + 1) as f32, ky * (sy + 1) as f32),
            size(kx * (width + 2) as f32, ky * (height + 2) as f32),
        );
        Some((full, clip))
    }
}

// The daemon sorts by (z, image ID). Don't reorder ties or sort per redraw.
pub(super) fn layers(p: &[Placement]) -> (&[Placement], &[Placement], &[Placement]) {
    let (behind_background, rest) = p.split_at(p.partition_point(|p| p.z < i32::MIN / 2));
    let (behind_text, over_text) = rest.split_at(rest.partition_point(|p| p.z < 0));
    (behind_background, behind_text, over_text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::px;

    #[test]
    fn texture_is_straight_bgra_with_extruded_edges() {
        let image = GraphicImage {
            id: 17,
            width: 2,
            height: 2,
            rgba: vec![255, 0, 0, 255, 3, 5, 7, 11, 21, 22, 23, 0, 41, 42, 43, 44],
        };
        let [a, b, c, d] = [
            [0, 0, 255, 255],
            [7, 5, 3, 11],
            [23, 22, 21, 0],
            [43, 42, 41, 44],
        ];
        assert_eq!(
            raster(&image).as_bytes(0).unwrap(),
            [a, a, b, b, a, a, b, b, c, c, d, d, c, c, d, d].concat()
        );
    }

    #[test]
    fn crop_and_offset_follow_signed_history_row_and_clip_to_visible_cells() {
        let p = Placement {
            image: 17,
            col: 1,
            row: -3,
            cols: 3,
            rows: 3,
            source: [4, 2, 8, 8],
            destination: [2, 8, 16, 32],
            z: -1,
        };
        let rect = |x, y, w, h| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let mut view = ImageViewport {
            origin: point(px(5.), px(10.)),
            cell: size(px(12.), px(20.)),
            history_offset: 2,
            clip: rect(10., 10., 22., 25.),
        };
        assert_eq!(
            view.bounds(&p, 20, 16),
            Some((rect(5., -15., 66., 90.), rect(20., 10., 12., 25.)))
        );
        view.history_offset = 0;
        assert_eq!(view.bounds(&p, 20, 16), None);
    }

    #[test]
    fn one_pixel_is_not_stretched_to_a_cell_unless_requested() {
        let cell = size(px(12.), px(20.));
        let origin = point(px(15.), px(30.));
        let view = ImageViewport {
            origin,
            cell,
            history_offset: 0,
            clip: Bounds::new(origin, cell),
        };
        let mut p = Placement {
            image: 1,
            col: 0,
            row: 0,
            cols: 1,
            rows: 1,
            source: [0, 0, 1, 1],
            destination: [0, 0, 1, 1],
            z: 0,
        };
        assert_eq!(
            view.bounds(&p, 1, 1).unwrap().1,
            Bounds::new(origin, size(px(1.5), px(1.25)))
        );
        p.destination = [0, 0, GRAPHIC_CELL_WIDTH, GRAPHIC_CELL_HEIGHT];
        assert_eq!(view.bounds(&p, 1, 1).unwrap().1, view.clip);
    }

    #[test]
    fn kitty_background_threshold_is_strict_and_zero_is_above_text() {
        let p = [i32::MIN, i32::MIN / 2 - 1, i32::MIN / 2, -1, 0, 42].map(|z| Placement {
            image: 1,
            col: 0,
            row: 0,
            cols: 1,
            rows: 1,
            source: [0, 0, 1, 1],
            destination: [0, 0, 1, 1],
            z,
        });
        assert_eq!(layers(&p), (&p[..2], &p[2..4], &p[4..]));
    }
}
