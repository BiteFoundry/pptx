//! Presentation display lists and their CPU raster sink.
pub mod chart_bridge;
pub mod fonts;
pub mod geom_paths;
pub mod omml_layout;
pub mod presets_187;
pub mod raster;
pub mod scene;
pub mod text_layout;

pub use geom_paths::{GeomResult, PathCmd, PathFillMode, StyledPath};
pub use raster::{render_scene_to_surface, render_scene_to_surface_filtered, render_slide_rgba};
pub use scene::*;
pub use text_layout::{
    font_is_pdf_embeddable, load_embedded_fonts, EmbeddedFontReport, EmbeddedFontStatus,
    TextBoxMeasure,
};

use bitefoundry_pptx::{CropRect, PptxDeck};
use cosmic_text::{fontdb, FontSystem};
use image::{ImageDecoder, ImageReader};
use resvg::usvg;
use std::{
    collections::VecDeque,
    fmt::{self, Write},
    hash::{DefaultHasher, Hasher},
    io::Cursor,
    sync::{Arc, LazyLock, Mutex, PoisonError},
};
use tiny_skia::{ColorU8, FillRule, LineJoin, Mask, Path, Pixmap, Stroke, Transform};

#[derive(Clone)]
pub struct MediaEntry {
    pub raw_bytes: Arc<Vec<u8>>,
    pub pixmap: Option<Arc<tiny_skia::Pixmap>>,
}

/// Values by key within a byte budget, least recently used first.
struct Lru<V> {
    items: VecDeque<(u64, V, usize)>,
    bytes: usize,
    budget: usize,
}

impl<V: Clone> Lru<V> {
    const fn new(budget: usize) -> Self {
        Self {
            items: VecDeque::new(),
            bytes: 0,
            budget,
        }
    }

    fn get(&mut self, key: u64) -> Option<V> {
        let pos = self.items.iter().position(|e| e.0 == key)?;
        let entry = self.items.remove(pos)?;
        let value = entry.1.clone();
        self.items.push_back(entry);
        Some(value)
    }

    /// The newest value stays even when it alone exceeds the budget. A value
    /// already under `key` is replaced.
    fn insert(&mut self, key: u64, value: V, bytes: usize) -> V {
        if let Some(pos) = self.items.iter().position(|e| e.0 == key) {
            self.bytes -= self.items.remove(pos).map_or(0, |e| e.2);
        }
        self.bytes += bytes;
        self.items.push_back((key, value.clone(), bytes));
        while self.bytes > self.budget && self.items.len() > 1 {
            if let Some((_, _, b)) = self.items.pop_front() {
                self.bytes -= b;
            }
        }
        value
    }

    fn retain(&mut self, keep: impl Fn(&V) -> bool) {
        self.items.retain(|e| keep(&e.1));
        self.bytes = self.items.iter().map(|e| e.2).sum();
    }
}

fn hash(parts: &[&[u8]]) -> u64 {
    let mut h = DefaultHasher::new();
    for p in parts {
        h.write(p);
    }
    h.finish()
}

/// Hashes the derived `Debug` text of display-list values, in which every field
/// counts and each enum names its variant.
struct Key(DefaultHasher);

impl fmt::Write for Key {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.write(s.as_bytes());
        Ok(())
    }
}

fn key(v: impl fmt::Debug) -> Key {
    let mut k = Key(DefaultHasher::new());
    let _ = write!(k, "{v:?}");
    k
}

const MAX_MEDIA_ENTRIES: usize = 64;
const MAX_MEDIA_BYTES: usize = 128 << 20;

/// A filtered group's layer, its pixels per point, and its reflection with its rectangle.
pub(crate) type FilteredLayers = (Pixmap, f32, Option<(Pixmap, [f32; 4])>);

#[derive(Clone)]
enum EffectEntry {
    Layer(Arc<(Pixmap, [f32; 4])>),
    Group(Arc<FilteredLayers>),
}

/// Least recently used entries are at the front. Increment the epoch on deck edits.
pub struct MediaCache {
    /// Entries with their raw and decoded bytes, and the sum of those.
    entries: VecDeque<(u64, String, MediaEntry, usize)>,
    entries_bytes: usize,
    /// Rasterized SVGs by source and size.
    svgs: Lru<Arc<Pixmap>>,
    /// Parsed SVGs, so a new size skips parsing.
    trees: Lru<Arc<usvg::Tree>>,
    /// Blurred effect layers and filtered groups by content and scale.
    effects: Lru<EffectEntry>,
    fontdb: Option<Arc<fontdb::Database>>,
    /// The font generation of `fontdb`, and of the SVGs and groups drawn with it.
    font_gen: u64,
}

impl Default for MediaCache {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            entries_bytes: 0,
            svgs: Lru::new(128 << 20),
            trees: Lru::new(64 << 20),
            effects: Lru::new(64 << 20),
            fontdb: None,
            font_gen: 0,
        }
    }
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
        if let Some(pos) = self
            .entries
            .iter()
            .position(|(epoch, part, ..)| *epoch == deck_epoch && *part == key)
        {
            let entry = self.entries.remove(pos).unwrap();
            self.entries.push_back(entry);
        } else {
            let bytes = deck.read_part_cached(media_part).map(|b| b.to_vec());
            let raw_bytes = Arc::new(bytes.unwrap_or_default());
            let pixmap = decode(&raw_bytes).map(|mut p| {
                effects.recolor(&mut p);
                Arc::new(p)
            });
            let pixels = pixmap.as_ref().map_or(0, |p| p.data().len());
            let bytes = raw_bytes.len().saturating_add(pixels);
            self.entries_bytes = self.entries_bytes.saturating_add(bytes);
            let entry = MediaEntry { raw_bytes, pixmap };
            self.entries.push_back((deck_epoch, key, entry, bytes));
            // The newest entry stays even when it alone is over budget.
            while self.entries.len() > MAX_MEDIA_ENTRIES
                || (self.entries.len() > 1 && self.entries_bytes > MAX_MEDIA_BYTES)
            {
                let old = self.entries.pop_front().map_or(0, |e| e.3);
                self.entries_bytes = self.entries_bytes.saturating_sub(old);
            }
        }
        &self.entries.back().unwrap().2
    }

    /// The SVG rasterized at `size` pixels.
    pub fn svg(&mut self, fonts: &FontSystem, svg: &[u8], size: [u32; 2]) -> Option<Arc<Pixmap>> {
        let id = hash(&[svg]);
        let key = hash(&[
            &id.to_le_bytes(),
            &size[0].to_le_bytes(),
            &size[1].to_le_bytes(),
        ]);
        if let Some(pix) = self.svgs.get(key) {
            return Some(pix);
        }
        let tree = match self.trees.get(id) {
            Some(tree) => tree,
            None => {
                let db = self
                    .fontdb
                    .get_or_insert_with(|| Arc::new(fonts.db().clone()))
                    .clone();
                let tree = Arc::new(svg_tree(svg, db)?);
                // A parsed tree is taken to weigh about four times its source.
                self.trees.insert(id, tree, svg.len().saturating_mul(4))
            }
        };
        let pix = Arc::new(svg_pixmap(&tree, size)?);
        let bytes = pix.data().len();
        Some(self.svgs.insert(key, pix, bytes))
    }

    /// [effect_pixmap], kept for repeated frames.
    pub fn effect(
        &mut self,
        path: &[PathCmd],
        effect: &SceneEffect,
        scale: f32,
    ) -> Option<Arc<(Pixmap, [f32; 4])>> {
        let key = key((0u8, path, effect, scale)).0.finish();
        if let Some(EffectEntry::Layer(layer)) = self.effects.get(key) {
            return Some(layer);
        }
        let layer = Arc::new(effect_pixmap(path, effect, scale)?);
        let (bytes, entry) = (layer.0.data().len(), EffectEntry::Layer(layer.clone()));
        self.effects.insert(key, entry, bytes);
        Some(layer)
    }

    /// A filtered group's layers at `scale`, made by `make` when not kept. Groups
    /// with ops the key leaves out are made each time.
    pub(crate) fn filtered(
        &mut self,
        deck_epoch: u64,
        op: &SceneOp,
        scale: f32,
        make: impl FnOnce(&mut Self) -> Option<FilteredLayers>,
    ) -> Option<Arc<FilteredLayers>> {
        let SceneOp::FilteredGroup {
            rect_pt,
            outline,
            soft_edge_pt,
            reflection,
            ops,
        } = op
        else {
            return None;
        };
        let mut k = key((1u8, deck_epoch, self.font_gen, scale, rect_pt, outline));
        let _ = write!(k, "{:?}", (soft_edge_pt, reflection));
        // Text and nested groups draw with fonts outside the key: made each time.
        for op in ops {
            let _ = match op {
                SceneOp::DrawSvg {
                    svg,
                    rect_pt,
                    src_crop,
                    opacity,
                } => write!(k, "{:?}", (hash(&[svg]), rect_pt, src_crop, opacity)),
                SceneOp::DrawText { .. } | SceneOp::FilteredGroup { .. } => {
                    return make(self).map(Arc::new);
                }
                _ => write!(k, "{op:?}"),
            };
        }
        let key = k.0.finish();
        if let Some(EffectEntry::Group(group)) = self.effects.get(key) {
            return Some(group);
        }
        let group = Arc::new(make(self)?);
        let bytes = group.0.data().len() + group.2.as_ref().map_or(0, |r| r.0.data().len());
        let entry = EffectEntry::Group(group.clone());
        self.effects.insert(key, entry, bytes);
        Some(group)
    }

    /// Draw SVG text with `db` from font generation `font_gen` on, dropping the
    /// SVGs and filtered groups drawn with other fonts.
    pub(crate) fn sync_fonts(&mut self, font_gen: u64, db: impl FnOnce() -> Arc<fontdb::Database>) {
        if self.font_gen != font_gen || self.fontdb.is_none() {
            self.font_gen = font_gen;
            self.fontdb = Some(db());
            self.trees.retain(|_| false);
            self.svgs.retain(|_| false);
            self.effects.retain(|e| matches!(e, EffectEntry::Layer(_)));
        }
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

/// EMF and WMF parts converted to SVG, by content, so each converts once.
static METAFILES: Mutex<Lru<Option<Arc<[u8]>>>> = Mutex::new(Lru::new(64 << 20));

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
    let bytes = deck.read_part_cached(part).ok()?;
    if ext == "svg" {
        return Some(bytes);
    }
    let key = hash(&[&bytes[..]]);
    let cached = METAFILES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(key);
    if let Some(svg) = cached {
        return svg;
    }
    let svg: Option<Arc<[u8]>> = metafile::to_svg(&bytes, Default::default())
        .ok()
        .map(|r| r.svg.into_bytes().into());
    let size = svg.as_ref().map_or(1, |s| s.len());
    METAFILES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(key, svg, size)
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

/// System fonts for SVG text outside a session, loaded once.
static SYSTEM_FONTS: LazyLock<Arc<fontdb::Database>> = LazyLock::new(|| {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    fonts::load_font_dir(&mut db);
    Arc::new(db)
});

/// Rasterize an SVG to a PNG of `w` x `h` pixels, e.g. the fallback image a picture stores beside it.
/// Sizes follow the image decoder's limits.
pub fn svg_to_png_bytes(svg: &[u8], w: u32, h: u32) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        w.max(h) <= 8192 && u64::from(w) * u64::from(h) <= 16_777_216,
        "SVG raster size {w}x{h} exceeds 8192 pixels per side or 16,777,216 pixels"
    );
    let options = usvg::Options {
        fontdb: SYSTEM_FONTS.clone(),
        ..Default::default()
    };
    let tree = usvg::Tree::from_data(svg, &options)?;
    let pix = svg_pixmap(&tree, [w, h])
        .ok_or_else(|| anyhow::anyhow!("Invalid SVG raster size {w}x{h}"))?;
    Ok(pix.encode_png()?)
}

/// An SVG parsed once and rasterized at its natural size, shrunk to fit `max_side`
/// pixels, as a PNG with that natural size.
pub(crate) fn svg_to_png_fitted(
    svg: &[u8],
    max_side: u32,
) -> anyhow::Result<(Vec<u8>, (f64, f64))> {
    let tree = svg_tree(svg, SYSTEM_FONTS.clone()).ok_or_else(|| anyhow::anyhow!("Invalid SVG"))?;
    let size = tree.size();
    let (w, h) = (f64::from(size.width()), f64::from(size.height()));
    anyhow::ensure!(w.max(h) > 0., "SVG has no size");
    let k = (f64::from(max_side) / w.max(h)).min(1.);
    let [pw, ph] = [w, h].map(|v| ((v * k).round() as u32).max(1));
    let size = format!("SVG raster size {pw}x{ph}");
    anyhow::ensure!(
        u64::from(pw) * u64::from(ph) <= 16_777_216,
        "{size} exceeds 16,777,216 pixels"
    );
    let pix = svg_pixmap(&tree, [pw, ph]).ok_or_else(|| anyhow::anyhow!("Invalid {size}"))?;
    Ok((pix.encode_png()?, (w, h)))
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
            let luma = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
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

/// `a:pattFill` presets (`ST_PresetPatternVal`) as 8 x 8 bitmaps, top row first and
/// most significant bit leftmost: the GDI+ hatch bitmaps PowerPoint draws. `lgGrid` is
/// GDI+'s alias of `cross`, and unknown names draw `pct50`.
pub fn pattern_bits(preset: &str) -> [u8; 8] {
    match preset {
        "horz" => [0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        "vert" => [0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80],
        "dnDiag" => [0x80, 0x40, 0x20, 0x10, 0x08, 0x04, 0x02, 0x01],
        "upDiag" => [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80],
        "cross" | "lgGrid" => [0xff, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80],
        "diagCross" => [0x81, 0x42, 0x24, 0x18, 0x18, 0x24, 0x42, 0x81],
        "pct5" => [0x80, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00],
        "pct10" => [0x80, 0x00, 0x08, 0x00, 0x80, 0x00, 0x08, 0x00],
        "pct20" => [0x88, 0x00, 0x22, 0x00, 0x88, 0x00, 0x22, 0x00],
        "pct25" => [0x88, 0x22, 0x88, 0x22, 0x88, 0x22, 0x88, 0x22],
        "pct30" => [0xaa, 0x44, 0xaa, 0x11, 0xaa, 0x44, 0xaa, 0x11],
        "pct40" => [0xaa, 0x55, 0xaa, 0x51, 0xaa, 0x55, 0xaa, 0x15],
        "pct50" => [0xaa, 0x55, 0xaa, 0x55, 0xaa, 0x55, 0xaa, 0x55],
        "pct60" => [0xee, 0x55, 0xbb, 0x55, 0xee, 0x55, 0xbb, 0x55],
        "pct70" => [0x77, 0xdd, 0x77, 0xdd, 0x77, 0xdd, 0x77, 0xdd],
        "pct75" => [0x77, 0xff, 0xdd, 0xff, 0x77, 0xff, 0xdd, 0xff],
        "pct80" => [0xef, 0xff, 0xfe, 0xff, 0xef, 0xff, 0xfe, 0xff],
        "pct90" => [0xff, 0xff, 0xff, 0xf7, 0xff, 0xff, 0xff, 0x7f],
        "ltDnDiag" => [0x88, 0x44, 0x22, 0x11, 0x88, 0x44, 0x22, 0x11],
        "ltUpDiag" => [0x11, 0x22, 0x44, 0x88, 0x11, 0x22, 0x44, 0x88],
        "dkDnDiag" => [0xcc, 0x66, 0x33, 0x99, 0xcc, 0x66, 0x33, 0x99],
        "dkUpDiag" => [0x33, 0x66, 0xcc, 0x99, 0x33, 0x66, 0xcc, 0x99],
        "wdDnDiag" => [0xc1, 0xe0, 0x70, 0x38, 0x1c, 0x0e, 0x07, 0x83],
        "wdUpDiag" => [0x83, 0x07, 0x0e, 0x1c, 0x38, 0x70, 0xe0, 0xc1],
        "ltVert" => [0x88, 0x88, 0x88, 0x88, 0x88, 0x88, 0x88, 0x88],
        "ltHorz" => [0xff, 0x00, 0x00, 0x00, 0xff, 0x00, 0x00, 0x00],
        "narVert" => [0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55],
        "narHorz" => [0xff, 0x00, 0xff, 0x00, 0xff, 0x00, 0xff, 0x00],
        "dkVert" => [0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc],
        "dkHorz" => [0xff, 0xff, 0x00, 0x00, 0xff, 0xff, 0x00, 0x00],
        "dashDnDiag" => [0x00, 0x00, 0x88, 0x44, 0x22, 0x11, 0x00, 0x00],
        "dashUpDiag" => [0x00, 0x00, 0x11, 0x22, 0x44, 0x88, 0x00, 0x00],
        "dashHorz" => [0xf0, 0x00, 0x00, 0x00, 0x0f, 0x00, 0x00, 0x00],
        "dashVert" => [0x80, 0x80, 0x80, 0x80, 0x08, 0x08, 0x08, 0x08],
        "smConfetti" => [0x80, 0x08, 0x40, 0x02, 0x10, 0x01, 0x20, 0x04],
        "lgConfetti" => [0xb1, 0x30, 0x03, 0x1b, 0xd8, 0xc0, 0x0c, 0x8d],
        "zigZag" => [0x81, 0x42, 0x24, 0x18, 0x81, 0x42, 0x24, 0x18],
        "wave" => [0x00, 0x18, 0x25, 0xc0, 0x00, 0x18, 0x25, 0xc0],
        "diagBrick" => [0x01, 0x02, 0x04, 0x08, 0x18, 0x24, 0x42, 0x81],
        "horzBrick" => [0xff, 0x80, 0x80, 0x80, 0xff, 0x08, 0x08, 0x08],
        "weave" => [0x88, 0x54, 0x22, 0x45, 0x88, 0x14, 0x22, 0x51],
        "plaid" => [0xaa, 0x55, 0xaa, 0x55, 0xf0, 0xf0, 0xf0, 0xf0],
        "divot" => [0x00, 0x10, 0x08, 0x10, 0x00, 0x80, 0x01, 0x80],
        "dotGrid" => [0xaa, 0x00, 0x80, 0x00, 0x80, 0x00, 0x80, 0x00],
        "dotDmnd" => [0x80, 0x00, 0x22, 0x00, 0x08, 0x00, 0x22, 0x00],
        "shingle" => [0x03, 0x84, 0x48, 0x30, 0x0c, 0x02, 0x01, 0x01],
        "trellis" => [0xff, 0x66, 0xff, 0x99, 0xff, 0x66, 0xff, 0x99],
        "sphere" => [0x77, 0x89, 0x8f, 0x8f, 0x77, 0x98, 0xf8, 0xf8],
        "smGrid" => [0xff, 0x88, 0x88, 0x88, 0xff, 0x88, 0x88, 0x88],
        "smCheck" => [0x99, 0x66, 0x66, 0x99, 0x99, 0x66, 0x66, 0x99],
        "lgCheck" => [0xf0, 0xf0, 0xf0, 0xf0, 0x0f, 0x0f, 0x0f, 0x0f],
        "openDmnd" => [0x82, 0x44, 0x28, 0x10, 0x28, 0x44, 0x82, 0x01],
        "solidDmnd" => [0x10, 0x38, 0x7c, 0xfe, 0x7c, 0x38, 0x10, 0x00],
        _ => [0xaa, 0x55, 0xaa, 0x55, 0xaa, 0x55, 0xaa, 0x55],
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

fn mul(a: u8, b: u8) -> u8 {
    ((u16::from(a) * u16::from(b) + 127) / 255) as u8
}

/// Pixels of a canvas covering `r` points, capped at the 4096 px raster limit.
fn canvas_size(r: [f32; 4], scale: f32) -> [u32; 2] {
    [r[2], r[3]].map(|v| (v * scale).ceil().clamp(1., 4096.) as u32)
}

/// Maps path points moved by `offset` onto the canvas of `r`.
fn to_canvas(r: [f32; 4], offset: [f32; 2], scale: f32) -> Transform {
    Transform::from_row(
        scale,
        0.,
        0.,
        scale,
        (offset[0] - r[0]) * scale,
        (offset[1] - r[1]) * scale,
    )
}

/// The coverage of `p` grown by `spread` points, or shrunk when it is negative.
fn coverage(p: &Path, [w, h]: [u32; 2], ts: Transform, spread: f32, scale: f32) -> Option<Mask> {
    let mut m = Mask::new(w, h)?;
    m.fill_path(p, FillRule::Winding, true, ts);
    let stroke = Stroke {
        width: 2. * spread.abs(),
        line_join: LineJoin::Round,
        ..Default::default()
    };
    if let Some(edge) = p.stroke(&stroke, scale).filter(|_| spread != 0.) {
        let mut band = Mask::new(w, h)?;
        band.fill_path(&edge, FillRule::Winding, true, ts);
        for (a, &b) in m.data_mut().iter_mut().zip(band.data()) {
            *a = if spread > 0. {
                (*a).max(b)
            } else {
                mul(*a, 255 - b)
            };
        }
    }
    Some(m)
}

/// Box radius in pixels for three passes that together reach `support_pt` points.
fn box_radius(support_pt: f32, scale: f32) -> usize {
    (support_pt * scale / 3.).round().max(0.) as usize
}

/// Three box passes per axis approximate a Gaussian blur of `channels`-byte pixels.
fn box_blur(data: &mut [u8], w: usize, h: usize, channels: usize, radius: usize) {
    if radius == 0 {
        return;
    }
    let r = radius as isize;
    let n = 2 * radius as u32 + 1;
    let mut line = vec![0u8; w.max(h) * channels];
    for (len, count, step, stride) in [
        (w, h, channels, w * channels),
        (h, w, w * channels, channels),
    ] {
        for i in 0..count {
            for _ in 0..3 {
                for k in 0..len {
                    line[k * channels..(k + 1) * channels]
                        .copy_from_slice(&data[i * stride + k * step..][..channels]);
                }
                for c in 0..channels {
                    let at = |k: isize| {
                        line[k.clamp(0, len as isize - 1) as usize * channels + c] as u32
                    };
                    let mut sum: u32 = (-r..=r).map(at).sum();
                    for k in 0..len as isize {
                        data[i * stride + k as usize * step + c] = ((sum + n / 2) / n) as u8;
                        sum = sum + at(k + r + 1) - at(k - r);
                    }
                }
            }
        }
    }
}

/// `color` at each pixel's coverage, premultiplied.
fn tint(m: &Mask, [r, g, b, a]: Color) -> Option<Pixmap> {
    let mut pix = Pixmap::new(m.width(), m.height())?;
    for (px, &c) in pix.pixels_mut().iter_mut().zip(m.data()) {
        *px = ColorU8::from_rgba(r, g, b, mul(c, a)).premultiply();
    }
    Some(pix)
}

/// The bitmap an effect layer draws, at `scale` pixels per point, with its
/// rectangle in the path's points. A blur reaches half its radius to each side
/// of the edge; a glow grows the shape by half its radius and fades over the rest.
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
        } => (color, 0., offset, blur_pt / 2.),
        SceneEffect::InnerShadow {
            color,
            blur_pt,
            offset,
        } => return inner_shadow_pixmap(path, color, blur_pt, offset, scale),
        SceneEffect::Glow { color, radius_pt } => (color, radius_pt / 2., [0.; 2], radius_pt / 2.),
    };
    let pad = spread + blur + 1. / scale;
    let r = [
        b.left() + offset[0] - pad,
        b.top() + offset[1] - pad,
        b.width() + 2. * pad,
        b.height() + 2. * pad,
    ];
    let px = canvas_size(r, scale);
    let mut m = coverage(&p, px, to_canvas(r, offset, scale), spread, scale)?;
    box_blur(
        m.data_mut(),
        px[0] as usize,
        px[1] as usize,
        1,
        box_radius(blur, scale),
    );
    Some((tint(&m, color)?, r))
}

/// `a:innerShdw`: the area around the shape, moved by `offset` and blurred, kept
/// inside the shape. Draw it over the shape's fill.
pub fn inner_shadow_pixmap(
    path: &[PathCmd],
    color: Color,
    blur_pt: f32,
    offset: [f32; 2],
    scale: f32,
) -> Option<(Pixmap, [f32; 4])> {
    let p = geom_paths::to_tiny_skia_path(path)?;
    let b = p.bounds();
    let pad = blur_pt / 2. + 1. / scale;
    let r = [
        b.left() - pad,
        b.top() - pad,
        b.width() + 2. * pad,
        b.height() + 2. * pad,
    ];
    let px = canvas_size(r, scale);
    let mut m = coverage(&p, px, to_canvas(r, offset, scale), 0., scale)?;
    m.invert();
    box_blur(
        m.data_mut(),
        px[0] as usize,
        px[1] as usize,
        1,
        box_radius(blur_pt / 2., scale),
    );
    let inside = coverage(&p, px, to_canvas(r, [0.; 2], scale), 0., scale)?;
    for (a, &b) in m.data_mut().iter_mut().zip(inside.data()) {
        *a = mul(*a, b);
    }
    Some((tint(&m, color)?, r))
}

/// `a:softEdge`: fades `layer`, the shape drawn alone at `scale` pixels per point over
/// `rect` points, to transparent over `radius_pt` inside the shape's edge.
pub fn soft_edge(layer: &mut Pixmap, rect: [f32; 4], path: &[PathCmd], radius_pt: f32, scale: f32) {
    let px = [layer.width(), layer.height()];
    let Some(mut m) = geom_paths::to_tiny_skia_path(path).and_then(|p| {
        coverage(
            &p,
            px,
            to_canvas(rect, [0.; 2], scale),
            -radius_pt / 2.,
            scale,
        )
    }) else {
        return;
    };
    box_blur(
        m.data_mut(),
        px[0] as usize,
        px[1] as usize,
        1,
        box_radius(radius_pt / 2., scale),
    );
    for (pixel, &c) in layer
        .data_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(m.data())
    {
        for v in pixel {
            *v = mul(*v, c);
        }
    }
}

/// `a:reflection` in points, with opacities from 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reflection {
    pub blur_pt: f32,
    /// From the shape's bottom edge to the reflection's top edge.
    pub offset: [f32; 2],
    pub start_alpha: f32,
    pub end_alpha: f32,
    /// Where the fade reaches `end_alpha`, as a fraction of the height.
    pub end_pos: f32,
}

/// `layer`, the shape drawn alone at `scale` pixels per point over `rect` points,
/// mirrored below its bottom edge and faded, with its rectangle in points.
pub fn reflection_pixmap(
    layer: &Pixmap,
    rect: [f32; 4],
    r: &Reflection,
    scale: f32,
) -> Option<(Pixmap, [f32; 4])> {
    let (w, h) = (layer.width() as usize, layer.height() as usize);
    let mut out = Pixmap::new(w as u32, h as u32)?;
    for (y, row) in out.data_mut().chunks_exact_mut(w * 4).enumerate() {
        let t = (y as f32 + 0.5) / h as f32;
        let alpha = if t < r.end_pos {
            r.start_alpha + (r.end_alpha - r.start_alpha) * t / r.end_pos
        } else {
            r.end_alpha
        };
        let a = (alpha.clamp(0., 1.) * 255.).round() as u8;
        for (d, &s) in row
            .iter_mut()
            .zip(&layer.data()[(h - 1 - y) * w * 4..][..w * 4])
        {
            *d = mul(s, a);
        }
    }
    box_blur(out.data_mut(), w, h, 4, box_radius(r.blur_pt / 2., scale));
    let [x, y, rw, rh] = rect;
    Some((out, [x + r.offset[0], y + rh + r.offset[1], rw, rh]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SQUARE: [PathCmd; 4] = [
        PathCmd::MoveTo(0., 0.),
        PathCmd::LineTo(8., 0.),
        PathCmd::LineTo(8., 8.),
        PathCmd::Close,
    ];

    #[test]
    fn lru_replaces_a_key_without_counting_it_twice() {
        let mut lru = Lru::new(100);
        lru.insert(1, "a", 40);
        lru.insert(1, "b", 50);
        assert_eq!((lru.items.len(), lru.bytes, lru.get(1)), (1, 50, Some("b")));
        lru.insert(2, "c", 50);
        assert_eq!((lru.items.len(), lru.bytes), (2, 100));
    }

    #[test]
    fn the_newest_entry_over_budget_stays_until_the_next_insert() {
        let mut lru = Lru::new(100);
        lru.insert(1, 1, 10);
        lru.insert(2, 2, 150);
        assert_eq!((lru.items.len(), lru.bytes), (1, 150));
        lru.insert(3, 3, 10);
        assert_eq!((lru.items.len(), lru.bytes, lru.get(2)), (1, 10, None));

        let deck = PptxDeck::blank().unwrap();
        let mut media = MediaCache::new();
        for i in 0..=MAX_MEDIA_ENTRIES {
            media.get(&deck, 1, &format!("ppt/media/{i}.png"));
        }
        assert_eq!(media.entries.len(), MAX_MEDIA_ENTRIES);
        assert!(!media.entries.iter().any(|e| e.1.ends_with("/0.png")));
        // An entry over the byte budget alone, as a huge picture leaves the cache.
        let entry = MediaEntry {
            raw_bytes: Arc::new(vec![1; 16]),
            pixmap: None,
        };
        media.entries = VecDeque::from([(1, "huge".into(), entry, MAX_MEDIA_BYTES + 1)]);
        media.entries_bytes = MAX_MEDIA_BYTES + 1;
        assert_eq!(media.get(&deck, 1, "huge").raw_bytes.len(), 16);
        assert_eq!(media.entries.len(), 1);
        media.get(&deck, 1, "ppt/media/next.png");
        assert_eq!((media.entries.len(), media.entries_bytes), (1, 0));
    }

    #[test]
    fn effect_keys_are_stable_and_follow_effect_and_scale() {
        let glow = |color| SceneEffect::Glow {
            color,
            radius_pt: 2.,
        };
        let shadow = SceneEffect::OuterShadow {
            color: [0, 0, 0, 255],
            blur_pt: 2.,
            offset: [1., 1.],
        };
        let id = |effect: &SceneEffect, scale: f32| key((0u8, &SQUARE, effect, scale)).0.finish();
        let red = glow([255, 0, 0, 255]);
        assert_eq!(id(&red, 1.), id(&red.clone(), 1.));
        for (effect, scale) in [(&red, 2.), (&glow([0, 0, 255, 255]), 1.), (&shadow, 1.)] {
            assert_ne!(id(&red, 1.), id(effect, scale));
        }
        let mut media = MediaCache::new();
        let layer = media.effect(&SQUARE, &red, 1.).unwrap();
        assert!(Arc::ptr_eq(
            &layer,
            &media.effect(&SQUARE, &red, 1.).unwrap()
        ));
        let doubled = media.effect(&SQUARE, &red, 2.).unwrap();
        assert!(doubled.0.width() > layer.0.width());
        media.effect(&SQUARE, &shadow, 1.).unwrap();
        assert_eq!(media.effects.items.len(), 3);
    }

    #[test]
    fn new_fonts_drop_svgs_and_filtered_groups() {
        let fonts = FontSystem::new_with_locale_and_db("en-US".into(), fontdb::Database::new());
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><rect width="4" height="4"/></svg>"#;
        let group = SceneOp::FilteredGroup {
            rect_pt: [0., 0., 8., 8.],
            outline: SQUARE.to_vec(),
            soft_edge_pt: Some(1.),
            reflection: None,
            ops: vec![SceneOp::FillPath {
                path: SQUARE.to_vec(),
                fill: SceneFill::Solid([0, 0, 0, 255]),
                even_odd: false,
            }],
        };
        let glow = SceneEffect::Glow {
            color: [0; 4],
            radius_pt: 1.,
        };
        let layers = || Some((Pixmap::new(4, 4).unwrap(), 1., None));
        let counts = |m: &MediaCache| {
            (
                m.trees.items.len(),
                m.svgs.items.len(),
                m.effects.items.len(),
            )
        };
        let mut media = MediaCache::new();
        media.sync_fonts(1, || Arc::new(fontdb::Database::new()));
        media.svg(&fonts, svg, [4, 4]).unwrap();
        media.effect(&SQUARE, &glow, 1.).unwrap();
        media.filtered(1, &group, 1., |_| layers()).unwrap();
        assert_eq!(counts(&media), (1, 1, 2));
        media.filtered(1, &group, 1., |_| unreachable!()).unwrap();
        media.sync_fonts(1, || unreachable!());
        assert_eq!(counts(&media), (1, 1, 2));
        media.sync_fonts(2, || Arc::new(fontdb::Database::new()));
        assert_eq!(counts(&media), (0, 0, 1));
        let mut made = false;
        media.filtered(1, &group, 1., |_| {
            made = true;
            layers()
        });
        assert!(made);
    }

    #[test]
    fn fitted_svg_png_keeps_the_natural_size() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100"><rect width="200" height="100" fill="red"/></svg>"#;
        for (max_side, size) in [(50, (50, 25)), (1000, (200, 100))] {
            let (png, natural) = svg_to_png_fitted(svg, max_side).unwrap();
            let pix = Pixmap::decode_png(&png).unwrap();
            assert_eq!(((pix.width(), pix.height()), natural), (size, (200., 100.)));
        }
        assert!(svg_to_png_fitted(b"not svg", 50).is_err());
        let huge = br#"<svg xmlns="http://www.w3.org/2000/svg" width="20000" height="20000"/>"#;
        assert!(svg_to_png_fitted(huge, 10_000).is_err());
        assert!(svg_to_png_fitted(huge, 1000).is_ok());
    }
}
