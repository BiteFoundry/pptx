//! Presentation display lists and their CPU raster sink.
pub mod chart_bridge;
pub mod geom_paths;
pub mod raster;
pub mod scene;
pub mod text_layout;

pub use geom_paths::PathCmd;
pub use raster::{render_scene_to_surface, render_slide_rgba};
pub use scene::*;
pub use text_layout::font_is_pdf_embeddable;

use bitefoundry_pptx::PptxDeck;
use image::{ImageDecoder, ImageReader};
use std::{collections::VecDeque, io::Cursor, sync::Arc};

#[derive(Clone)]
pub struct MediaEntry {
    pub raw_bytes: Arc<Vec<u8>>,
    pub pixmap: Option<Arc<tiny_skia::Pixmap>>,
}

/// Least recently used entries are at the front. Increment the epoch on deck edits.
#[derive(Default)]
pub struct MediaCache {
    entries: VecDeque<(u64, String, MediaEntry)>,
}

impl MediaCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&mut self, deck: &PptxDeck, deck_epoch: u64, media_part: &str) -> &MediaEntry {
        let entry = if let Some(pos) = self
            .entries
            .iter()
            .position(|(epoch, part, _)| *epoch == deck_epoch && part == media_part)
        {
            self.entries.remove(pos).unwrap()
        } else {
            if self.entries.len() == 64 {
                self.entries.pop_front();
            }
            let raw_bytes = Arc::new(deck.package().read_part(media_part).unwrap_or_default());
            let pixmap = decode(&raw_bytes).map(Arc::new);
            (
                deck_epoch,
                media_part.into(),
                MediaEntry { raw_bytes, pixmap },
            )
        };
        self.entries.push_back(entry);
        &self.entries.back().unwrap().2
    }
}

pub(crate) fn decode(bytes: &[u8]) -> Option<tiny_skia::Pixmap> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits.clone());
    let decoder = reader.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    limits.check_dimensions(w, h).ok()?;
    if w * h > 16_777_216 {
        return None;
    }
    limits.reserve(decoder.total_bytes()).ok()?;
    let rgba = image::DynamicImage::from_decoder(decoder)
        .ok()?
        .into_rgba8();
    bitefoundry_pixel_ui::rgba_to_premultiplied_pixmap(w, h, &rgba)
}
