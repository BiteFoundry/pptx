//! Presentation display lists and their CPU raster sink.
pub mod chart_bridge;
pub mod geom_paths;
pub mod omml_layout;
pub mod presets_187;
pub mod raster;
pub mod scene;
pub mod text_layout;

pub use geom_paths::{GeomResult, PathCmd, PathFillMode, StyledPath};
pub use raster::{render_scene_to_surface, render_slide_rgba};
pub use scene::*;
pub use text_layout::{font_is_pdf_embeddable, TextBoxMeasure};

use bitefoundry_pptx::{CropRect, PptxDeck};
use cosmic_text::{fontdb, FontSystem};
use image::{ImageDecoder, ImageReader};
use resvg::usvg;
use std::{
    collections::VecDeque,
    hash::{DefaultHasher, Hasher},
    io::Cursor,
    sync::Arc,
};
use tiny_skia::{ColorU8, FillRule, Paint, Pixmap, Stroke, Transform};

#[derive(Clone)]
pub struct MediaEntry {
    pub raw_bytes: Arc<Vec<u8>>,
    pub pixmap: Option<Arc<tiny_skia::Pixmap>>,
}

/// Least recently used entries are at the front. Increment the epoch on deck edits.
#[derive(Default)]
pub struct MediaCache {
    entries: VecDeque<(u64, String, MediaEntry)>,
    svgs: VecDeque<(u64, [u32; 2], Arc<Pixmap>)>,
    fontdb: Option<Arc<fontdb::Database>>,
}

impl MediaCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&mut self, deck: &PptxDeck, deck_epoch: u64, media_part: &str) -> &MediaEntry {
        self.get_with(deck, deck_epoch, media_part, &ImageEffects::default())
    }

    /// The part decoded with the picture's recoloring applied.
    pub fn get_with(
        &mut self,
        deck: &PptxDeck,
        deck_epoch: u64,
        media_part: &str,
        effects: &ImageEffects,
    ) -> &MediaEntry {
        let key = effects.key(media_part);
        let entry = if let Some(pos) = self
            .entries
            .iter()
            .position(|(epoch, part, _)| *epoch == deck_epoch && *part == key)
        {
            self.entries.remove(pos).unwrap()
        } else {
            if self.entries.len() == 64 {
                self.entries.pop_front();
            }
            let raw_bytes = Arc::new(deck.package().read_part(media_part).unwrap_or_default());
            let pixmap = decode(&raw_bytes).map(|mut p| {
                effects.recolor(&mut p);
                Arc::new(p)
            });
            (deck_epoch, key, MediaEntry { raw_bytes, pixmap })
        };
        self.entries.push_back(entry);
        &self.entries.back().unwrap().2
    }

    /// The SVG rasterized at `size` pixels.
    pub fn svg(&mut self, fonts: &FontSystem, svg: &[u8], size: [u32; 2]) -> Option<Arc<Pixmap>> {
        let mut hash = DefaultHasher::new();
        hash.write(svg);
        let key = hash.finish();
        if let Some(pos) = self
            .svgs
            .iter()
            .position(|(k, s, _)| *k == key && *s == size)
        {
            let entry = self.svgs.remove(pos).unwrap();
            self.svgs.push_back(entry);
        } else {
            let db = self
                .fontdb
                .get_or_insert_with(|| Arc::new(fonts.db().clone()))
                .clone();
            let pix = svg_pixmap(&svg_tree(svg, db)?, size)?;
            if self.svgs.len() == 64 {
                self.svgs.pop_front();
            }
            self.svgs.push_back((key, size, Arc::new(pix)));
        }
        self.svgs.back().map(|e| e.2.clone())
    }
}

/// Decode a raster part (PNG, JPEG, GIF, BMP, WebP or TIFF).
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

/// A vector media part as SVG: SVG parts as stored, EMF and WMF converted.
/// None for raster parts.
pub fn vector_media(deck: &PptxDeck, part: &str) -> Option<Arc<[u8]>> {
    let ext = part
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(ext.as_str(), "svg" | "emf" | "wmf") {
        return None;
    }
    let bytes = deck.package().read_part(part).ok()?;
    if ext == "svg" {
        return Some(bytes.into());
    }
    metafile::to_svg(&bytes, Default::default())
        .ok()
        .map(|r| r.svg.into_bytes().into())
}

pub(crate) fn svg_tree(svg: &[u8], fontdb: Arc<fontdb::Database>) -> Option<usvg::Tree> {
    let options = usvg::Options {
        fontdb,
        ..Default::default()
    };
    usvg::Tree::from_data(svg, &options).ok()
}

fn svg_pixmap(tree: &usvg::Tree, [w, h]: [u32; 2]) -> Option<Pixmap> {
    let mut pix = Pixmap::new(w, h)?;
    let s = tree.size();
    resvg::render(
        tree,
        Transform::from_scale(w as f32 / s.width(), h as f32 / s.height()),
        &mut pix.as_mut(),
    );
    Some(pix)
}

/// Rasterize an SVG to a PNG of `w` x `h` pixels, e.g. the fallback image a picture stores beside it.
pub fn svg_to_png_bytes(svg: &[u8], w: u32, h: u32) -> anyhow::Result<Vec<u8>> {
    let mut options = usvg::Options::default();
    options.fontdb_mut().load_system_fonts();
    let tree = usvg::Tree::from_data(svg, &options)?;
    let pix = svg_pixmap(&tree, [w, h])
        .ok_or_else(|| anyhow::anyhow!("Invalid SVG raster size {w}x{h}"))?;
    Ok(pix.encode_png()?)
}

/// The whole image's rectangle when `crop` (in 1000ths of a percent) shows `r`.
pub fn crop_box([x, y, w, h]: [f32; 4], crop: Option<CropRect>) -> Option<[f32; 4]> {
    let c = crop.unwrap_or_default();
    let [l, t, r, b] = [c.left, c.top, c.right, c.bottom].map(|v| v as f32 / 100000.);
    let (cw, ch) = (1. - l - r, 1. - t - b);
    if cw <= 0. || ch <= 0. {
        return None;
    }
    let (dw, dh) = (w / cw, h / ch);
    Some([x - l * dw, y - t * dh, dw, dh])
}

/// `a:blip` recoloring and `a:tile`, with colors resolved.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImageEffects {
    pub grayscale: bool,
    /// Brightness and contrast, -1 to 1.
    pub bright: f32,
    pub contrast: f32,
    /// Dark and light colors that replace the image's luminance.
    pub duotone: Option<[Color; 2]>,
    pub tile: Option<ImageTile>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageTile {
    pub offset_pt: [f32; 2],
    /// Scale of the image's size at 96 DPI.
    pub scale: [f32; 2],
}

impl ImageEffects {
    pub(crate) fn recolors(&self) -> bool {
        self.grayscale || self.bright != 0. || self.contrast != 0. || self.duotone.is_some()
    }

    /// The cache key of the part's pixels after recoloring.
    pub fn key(&self, part: &str) -> String {
        if self.recolors() {
            format!(
                "{part}\0{:?}",
                (self.grayscale, self.bright, self.contrast, self.duotone)
            )
        } else {
            part.into()
        }
    }

    pub fn recolor(&self, pix: &mut Pixmap) {
        if !self.recolors() {
            return;
        }
        let gain = if self.contrast >= 0. {
            1. / (1. - self.contrast).max(0.01)
        } else {
            1. + self.contrast
        };
        for px in pix.pixels_mut() {
            let a = px.alpha();
            if a == 0 {
                continue;
            }
            let mut c = [px.red(), px.green(), px.blue()].map(|v| v as f32 / a as f32);
            let luma = 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
            if let Some([dark, light]) = self.duotone {
                c = [0, 1, 2]
                    .map(|i| (dark[i] as f32 + (light[i] as f32 - dark[i] as f32) * luma) / 255.);
            } else if self.grayscale {
                c = [luma; 3];
            }
            let [r, g, b] = c.map(|v| {
                (((v - 0.5) * gain + 0.5 + self.bright).clamp(0., 1.) * 255.).round() as u8
            });
            *px = ColorU8::from_rgba(r, g, b, a).premultiply();
        }
    }
}

/// The tiles covering `r` for an image of `px` pixels.
pub fn tile_rects(r: [f32; 4], tile: &ImageTile, px: [u32; 2]) -> Vec<[f32; 4]> {
    let [x, y, w, h] = r;
    let tw = px[0] as f32 * 0.75 * tile.scale[0];
    let th = px[1] as f32 * 0.75 * tile.scale[1];
    if !(tw > 0.5 && th > 0.5) {
        return vec![r];
    }
    let x0 = x + tile.offset_pt[0].rem_euclid(tw) - tw;
    let y0 = y + tile.offset_pt[1].rem_euclid(th) - th;
    let mut out = vec![];
    let mut ty = y0;
    while ty < y + h {
        let mut tx = x0;
        while tx < x + w {
            out.push([tx, ty, tw, th]);
            tx += tw;
        }
        ty += th;
    }
    out
}

/// `a:pattFill` presets as 8 x 8 bitmaps, most significant bit leftmost.
pub fn pattern_bits(preset: &str) -> [u8; 8] {
    let rows = |a: u8, b: u8| [a, b, a, b, a, b, a, b];
    let inv = |p: [u8; 8]| p.map(|v| !v);
    match preset {
        "pct5" => [0x80, 0, 0, 0, 0x08, 0, 0, 0],
        "pct10" => [0x80, 0, 0x08, 0, 0x80, 0, 0x08, 0],
        "pct20" => [0x88, 0, 0x22, 0, 0x88, 0, 0x22, 0],
        "pct25" => rows(0x88, 0x22),
        "pct30" => [0xaa, 0x44, 0xaa, 0x11, 0xaa, 0x44, 0xaa, 0x11],
        "pct40" => [0xaa, 0x55, 0xaa, 0x15, 0xaa, 0x55, 0xaa, 0x51],
        "pct60" => inv(pattern_bits("pct40")),
        "pct70" => inv(pattern_bits("pct30")),
        "pct75" => inv(pattern_bits("pct25")),
        "pct80" => inv(pattern_bits("pct20")),
        "pct90" => inv(pattern_bits("pct10")),
        "horz" => [0xff, 0, 0, 0, 0, 0, 0, 0],
        "ltHorz" => [0xff, 0, 0, 0, 0xff, 0, 0, 0],
        "narHorz" => rows(0xff, 0),
        "dkHorz" => [0xff, 0xff, 0, 0, 0xff, 0xff, 0, 0],
        "dashHorz" => [0xf0, 0, 0, 0, 0x0f, 0, 0, 0],
        "vert" => [0x80; 8],
        "ltVert" => [0x88; 8],
        "narVert" => [0xaa; 8],
        "dkVert" => [0xcc; 8],
        "dashVert" => [0x80, 0x80, 0x80, 0x80, 0x08, 0x08, 0x08, 0x08],
        "cross" | "lgGrid" => [0xff, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80],
        "smGrid" => [0xff, 0x88, 0x88, 0x88, 0xff, 0x88, 0x88, 0x88],
        "dnDiag" => [0x80, 0x40, 0x20, 0x10, 0x08, 0x04, 0x02, 0x01],
        "upDiag" => [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80],
        "ltDnDiag" => [0x88, 0x44, 0x22, 0x11, 0x88, 0x44, 0x22, 0x11],
        "ltUpDiag" => [0x11, 0x22, 0x44, 0x88, 0x11, 0x22, 0x44, 0x88],
        "dkDnDiag" => [0xcc, 0x66, 0x33, 0x99, 0xcc, 0x66, 0x33, 0x99],
        "dkUpDiag" => [0x33, 0x66, 0xcc, 0x99, 0x33, 0x66, 0xcc, 0x99],
        "wdDnDiag" => [0xc1, 0xe0, 0x70, 0x38, 0x1c, 0x0e, 0x07, 0x83],
        "wdUpDiag" => [0x83, 0x07, 0x0e, 0x1c, 0x38, 0x70, 0xe0, 0xc1],
        "diagCross" => [0x81, 0x42, 0x24, 0x18, 0x18, 0x24, 0x42, 0x81],
        "smCheck" => [0xcc, 0xcc, 0x33, 0x33, 0xcc, 0xcc, 0x33, 0x33],
        "lgCheck" => [0xf0, 0xf0, 0xf0, 0xf0, 0x0f, 0x0f, 0x0f, 0x0f],
        _ => rows(0xaa, 0x55),
    }
}

/// One pattern tile in pixels: set bits take `fg`, the others `bg`.
pub fn pattern_tile(preset: &str, fg: Color, bg: Color) -> Option<Pixmap> {
    let bits = pattern_bits(preset);
    let rgba: Vec<u8> = (0..64)
        .flat_map(|i| {
            if bits[i / 8] & (0x80 >> (i % 8)) != 0 {
                fg
            } else {
                bg
            }
        })
        .collect();
    bitefoundry_pixel_ui::rgba_to_premultiplied_pixmap(8, 8, &rgba)
}

/// The bitmap an effect layer draws, at `scale` pixels per point, with its
/// rectangle in the path's points.
pub fn effect_pixmap(
    path: &[PathCmd],
    effect: &SceneEffect,
    scale: f32,
) -> Option<(Pixmap, [f32; 4])> {
    let p = geom_paths::to_tiny_skia_path(path)?;
    let b = p.bounds();
    let (color, spread, offset, blur) = match *effect {
        SceneEffect::OuterShadow {
            color,
            blur_pt,
            offset,
        } => (color, 0., offset, blur_pt),
        SceneEffect::Glow { color, radius_pt } => (color, radius_pt, [0.; 2], radius_pt / 2.),
    };
    let pad = spread + blur;
    let r = [
        b.left() + offset[0] - pad,
        b.top() + offset[1] - pad,
        b.width() + 2. * pad,
        b.height() + 2. * pad,
    ];
    let mut pix = Pixmap::new(
        (r[2] * scale).ceil().max(1.) as u32,
        (r[3] * scale).ceil().max(1.) as u32,
    )?;
    let ts = Transform::from_row(
        scale,
        0.,
        0.,
        scale,
        (offset[0] - r[0]) * scale,
        (offset[1] - r[1]) * scale,
    );
    let mut paint = Paint::default();
    paint.set_color_rgba8(color[0], color[1], color[2], color[3]);
    pix.fill_path(&p, &paint, FillRule::Winding, ts, None);
    if spread > 0. {
        let stroke = Stroke {
            width: 2. * spread,
            line_join: tiny_skia::LineJoin::Round,
            ..Default::default()
        };
        pix.stroke_path(&p, &paint, &stroke, ts, None);
    }
    blur_pixmap(&mut pix, (blur * scale / 2.).round() as usize);
    Some((pix, r))
}

/// Three box passes per axis approximate a Gaussian blur of the premultiplied pixels.
fn blur_pixmap(pix: &mut Pixmap, radius: usize) {
    if radius == 0 {
        return;
    }
    let (w, h) = (pix.width() as usize, pix.height() as usize);
    let data = pix.data_mut();
    let mut line = vec![0u8; w.max(h) * 4];
    for (len, count, step, stride) in [(w, h, 4, w * 4), (h, w, w * 4, 4)] {
        for i in 0..count {
            for _ in 0..3 {
                for k in 0..len {
                    line[k * 4..k * 4 + 4].copy_from_slice(&data[i * stride + k * step..][..4]);
                }
                for c in 0..4 {
                    let at = |k: isize| line[k.clamp(0, len as isize - 1) as usize * 4 + c] as u32;
                    let mut sum: u32 = (-(radius as isize)..=radius as isize).map(at).sum();
                    let n = 2 * radius as u32 + 1;
                    for k in 0..len {
                        data[i * stride + k * step + c] = (sum / n) as u8;
                        sum = sum + at(k as isize + radius as isize + 1)
                            - at(k as isize - radius as isize);
                    }
                }
            }
        }
    }
}
