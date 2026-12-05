use std::{collections::BTreeMap, sync::Arc};

use anyhow::{Context, Result, ensure};
use astynomux_core::protocol::{
    GRAPHIC_CELL_HEIGHT, GRAPHIC_CELL_WIDTH, GraphicImage, MAX_GRAPHICS_BYTES, MAX_IMAGE_BYTES,
    MAX_IMAGE_DIMENSION, MAX_PLACEMENTS, Placement,
};

pub(super) type Images = BTreeMap<u64, Arc<GraphicImage>>;

fn fits([x, y, w, h]: [u32; 4], width: u32, height: u32) -> bool {
    w != 0 && h != 0 && w <= width && h <= height && x <= width - w && y <= height - h
}

// Resolve this screen's references before publishing anything. A skipped UI
// paint is harmless: the watch owns the entire resource set of its latest cut.
pub(super) fn resolve(
    placements: &[Placement],
    incoming: Vec<Arc<GraphicImage>>,
    previous: Option<&Images>,
) -> Result<Images> {
    // The active alternate and retained primary history can both be visible.
    ensure!(
        placements.len() <= 2 * MAX_PLACEMENTS,
        "too many placements"
    );
    ensure!(incoming.len() <= placements.len(), "unplaced image payload");
    let mut fresh = Images::new();
    for image in incoming {
        let pixels = u64::from(image.width) * u64::from(image.height);
        ensure!(
            image.id != 0
                && image.width <= MAX_IMAGE_DIMENSION
                && image.height <= MAX_IMAGE_DIMENSION
                && pixels > 0
                && pixels <= (MAX_IMAGE_BYTES / 4) as u64
                && pixels * 4 == image.rgba.len() as u64,
            "invalid RGBA dimensions"
        );
        ensure!(
            !previous.is_some_and(|p| p.contains_key(&image.id))
                && fresh.insert(image.id, image).is_none(),
            "redefined image resource"
        );
    }
    let mut images = Images::new();
    let mut bytes = 0;
    for p in placements {
        let image = match images.entry(p.image) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let image = fresh
                    .remove(&p.image)
                    .or_else(|| previous?.get(&p.image).cloned())
                    .context("placement references missing image")?;
                bytes += image.rgba.len();
                ensure!(
                    bytes <= 2 * MAX_GRAPHICS_BYTES,
                    "too many retained image bytes"
                );
                entry.insert(image)
            }
        };
        ensure!(
            fits(p.source, image.width, image.height)
                && fits(
                    p.destination,
                    u32::from(p.cols) * GRAPHIC_CELL_WIDTH,
                    u32::from(p.rows) * GRAPHIC_CELL_HEIGHT
                ),
            "placement rectangle outside image or cell box"
        );
    }
    ensure!(fresh.is_empty(), "unplaced image payload");
    Ok(images)
}
