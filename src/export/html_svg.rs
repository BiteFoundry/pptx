//! Self-contained SVG slides and HTML decks, replaying the display list PDF export draws.
use super::{
    pdf_png::{
        check_target, figure_alts, filtered_layers, jpeg_components, selected, show_jump,
        slide_title, write_atomic, write_batch,
    },
    ExportOptions,
};
use crate::{
    ops::{bad, Result},
    render::fonts::{MissingGlyphs, RenderWarning},
    render::{self, Color, ImageEffects, PathCmd, SceneFill, SceneOp, ShapedTextRun, SlideScene},
    render::{StrokeCap, StrokeJoin},
};
use bitefoundry_pptx::{CropRect, HyperlinkAction, PptxDeck, SlideInfo, TextBody};
use cosmic_text::{fontdb, FontSystem};
use serde::Serialize;
use std::{
    collections::HashMap,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Debug, Clone, Serialize)]
pub struct SvgExportResult {
    pub files: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<RenderWarning>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HtmlExportResult {
    pub output_path: PathBuf,
    pub slides: usize,
    pub bytes: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<RenderWarning>,
}

/// RFC 4648 base64 with padding.
pub(crate) fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                ABC[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

/// Text for XML and HTML content and attributes. Characters XML forbids become spaces.
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\t' | '\n' | '\r' => out.push(ch),
            c if c < ' ' || matches!(c, '\u{fffe}' | '\u{ffff}') => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// A coordinate with at most three decimals.
fn num(v: f32) -> String {
    let s = format!("{:.3}", if v.is_finite() { v } else { 0. });
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0" } else { s }.to_owned()
}

fn hex([r, g, b, _]: Color) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// ` {attr}="#rrggbb"`, with its opacity when translucent.
fn solid(attr: &str, color: Color) -> String {
    let mut out = format!(r#" {attr}="{}""#, hex(color));
    if color[3] < 255 {
        out.push_str(&format!(
            r#" {attr}-opacity="{}""#,
            num(color[3] as f32 / 255.)
        ));
    }
    out
}

fn opacity(v: f32) -> String {
    if v < 1. {
        format!(r#" opacity="{}""#, num(v.max(0.)))
    } else {
        String::new()
    }
}

fn path_data(cmds: &[PathCmd]) -> Option<String> {
    let mut out = String::new();
    for &cmd in cmds {
        let (op, pts, len) = match cmd {
            PathCmd::MoveTo(x, y) => ('M', [x, y, 0., 0., 0., 0.], 2),
            PathCmd::LineTo(x, y) => ('L', [x, y, 0., 0., 0., 0.], 2),
            PathCmd::QuadTo(a, b, x, y) => ('Q', [a, b, x, y, 0., 0.], 4),
            PathCmd::CubicTo(a, b, c, d, x, y) => ('C', [a, b, c, d, x, y], 6),
            PathCmd::Close => ('Z', [0.; 6], 0),
        };
        if !pts.iter().all(|v| v.is_finite()) {
            return None;
        }
        out.push(op);
        for v in &pts[..len] {
            out.push(' ');
            out.push_str(&num(*v));
        }
    }
    (!out.is_empty()).then_some(out)
}

/// A ` <rect>` for a positive, finite rectangle.
fn rect([x, y, w, h]: [f32; 4], attrs: &str) -> Option<String> {
    let valid = w > 0. && h > 0. && [x, y, w, h].into_iter().all(f32::is_finite);
    valid.then(|| {
        let [x, y, w, h] = [x, y, w, h].map(num);
        format!(r#"<rect x="{x}" y="{y}" width="{w}" height="{h}"{attrs}/>"#)
    })
}

fn stroke_attrs(width: f32, dash: &Option<Vec<f32>>, cap: StrokeCap, join: StrokeJoin) -> String {
    let cap = match cap {
        StrokeCap::Butt => "butt",
        StrokeCap::Square => "square",
        StrokeCap::Round => "round",
    };
    let join = match join {
        StrokeJoin::Miter => "miter",
        StrokeJoin::Bevel => "bevel",
        StrokeJoin::Round => "round",
    };
    let mut out = format!(
        r#" stroke-width="{}" stroke-linecap="{cap}" stroke-linejoin="{join}" stroke-miterlimit="10""#,
        num(width)
    );
    if let Some(dash) = dash.as_ref().filter(|d| !d.is_empty()) {
        let dash: Vec<_> = dash.iter().map(|v| num(v.max(0.))).collect();
        out.push_str(&format!(r#" stroke-dasharray="{}""#, dash.join(" ")));
    }
    out
}

fn png_uri(pix: &tiny_skia::Pixmap) -> Option<String> {
    let png = pix.encode_png().ok()?;
    Some(format!("data:image/png;base64,{}", base64(&png)))
}

/// A picture part as a data URI and its size in pixels. Undecodable parts are None.
fn image_uri(deck: &PptxDeck, part: &str, effects: &ImageEffects) -> Option<(String, [u32; 2])> {
    if part.is_empty() {
        return None;
    }
    let bytes = deck.package().read_part(part).ok()?;
    // Decode with the raster limits even when the original bytes are kept.
    let mut pix = render::decode(&bytes)?;
    let size = [pix.width(), pix.height()];
    if effects.recolors() {
        effects.recolor(&mut pix);
        return Some((png_uri(&pix)?, size));
    }
    let mime = if bytes.starts_with(&[0xff, 0xd8]) && jpeg_components(&bytes) != Some(4) {
        "jpeg"
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else {
        return Some((png_uri(&pix)?, size));
    };
    Some((format!("data:image/{mime};base64,{}", base64(&bytes)), size))
}

/// What a link goes to among the exported slides.
enum Href {
    Slide(usize),
    Url(String),
}

/// Web and mail links only; other schemes, such as `javascript:` and `file:`, are dropped.
fn link_target(target: &HyperlinkAction, pos: usize, slides: &[&SlideInfo]) -> Option<Href> {
    match target {
        HyperlinkAction::External(url) => {
            let url = url.trim();
            let (scheme, _) = url.split_once(':')?;
            let web = ["http", "https", "mailto"]
                .iter()
                .any(|s| scheme.eq_ignore_ascii_case(s));
            web.then(|| Href::Url(url.to_owned()))
        }
        HyperlinkAction::SlideJump {
            target_slide_id, ..
        } => slides
            .iter()
            .position(|s| s.slide_id == *target_slide_id)
            .map(Href::Slide),
        HyperlinkAction::Builtin(action) => show_jump(action, pos, slides.len()).map(Href::Slide),
    }
}

/// Image data URIs by part and effects, the raster state of filtered groups, and the text no
/// font can draw.
#[derive(Default)]
struct Images {
    uris: HashMap<String, Option<(String, [u32; 2])>>,
    media: render::MediaCache,
    swash: Option<cosmic_text::SwashCache>,
    missing: MissingGlyphs,
}

/// One slide's SVG markup, with element ids that start with `prefix`.
struct SvgSlide<'a> {
    deck: &'a PptxDeck,
    fonts: &'a mut FontSystem,
    images: &'a mut Images,
    prefix: &'a str,
    ids: usize,
    defs: String,
    out: String,
    /// Whether each pushed transform or clip opened a group.
    open: Vec<bool>,
}

impl SvgSlide<'_> {
    fn id(&mut self, kind: char) -> String {
        self.ids += 1;
        format!("{}{kind}{}", self.prefix, self.ids)
    }

    /// A group clipped to `shape`, which the caller closes.
    fn clip(&mut self, shape: &str) {
        let id = self.id('c');
        self.defs
            .push_str(&format!(r#"<clipPath id="{id}">{shape}</clipPath>"#));
        self.out.push_str(&format!(r#"<g clip-path="url(#{id})">"#));
    }

    /// ` {attr}="…"` for a fill, defining its gradient. None for gradients without stops.
    fn paint(&mut self, ink: &SceneFill, attr: &str) -> Option<String> {
        let stops = match ink {
            SceneFill::Solid(c) => return Some(solid(attr, *c)),
            SceneFill::LinearGradient { stops, .. } | SceneFill::RadialGradient { stops, .. } => {
                stops
            }
        };
        if stops.len() < 2 {
            return stops.first().map(|s| solid(attr, s.1));
        }
        let id = self.id('g');
        let (tag, geometry) = match *ink {
            SceneFill::LinearGradient {
                start: [x1, y1],
                end: [x2, y2],
                ..
            } => (
                "linearGradient",
                format!(
                    r#"x1="{}" y1="{}" x2="{}" y2="{}""#,
                    num(x1),
                    num(y1),
                    num(x2),
                    num(y2)
                ),
            ),
            SceneFill::RadialGradient {
                center: [cx, cy],
                radius,
                ..
            } => (
                "radialGradient",
                format!(r#"cx="{}" cy="{}" r="{}""#, num(cx), num(cy), num(radius)),
            ),
            SceneFill::Solid(_) => unreachable!(),
        };
        self.defs.push_str(&format!(
            r#"<{tag} id="{id}" gradientUnits="userSpaceOnUse" {geometry}>"#
        ));
        for &(t, color) in stops {
            self.defs.push_str(&format!(
                r#"<stop offset="{}"{}/>"#,
                num(t.clamp(0., 1.)),
                solid("stop-color", color).replace("stop-color-opacity", "stop-opacity")
            ));
        }
        self.defs.push_str(&format!("</{tag}>"));
        Some(format!(r#" {attr}="url(#{id})""#))
    }

    /// An `a:pattFill` tile, 0.75 pt per pattern pixel as in the raster and PDF sinks.
    fn pattern(&mut self, preset: &str, fg: Color, bg: Color) -> String {
        const PX: f32 = 0.75;
        let id = self.id('p');
        let mut cells = String::new();
        for (row, bits) in render::pattern_bits(preset).into_iter().enumerate() {
            for col in (0..8).filter(|c| bits & (0x80 >> c) != 0) {
                let [x, y] = [col as f32 * PX, row as f32 * PX].map(num);
                cells.push_str(&format!("M{x} {y}h{0}v{0}h-{0}Z", num(PX)));
            }
        }
        let size = num(8. * PX);
        self.defs.push_str(&format!(
            r#"<pattern id="{id}" patternUnits="userSpaceOnUse" width="{size}" height="{size}"><rect width="{size}" height="{size}"{}/>"#,
            solid("fill", bg)
        ));
        if !cells.is_empty() {
            self.defs
                .push_str(&format!(r#"<path d="{cells}"{}/>"#, solid("fill", fg)));
        }
        self.defs.push_str("</pattern>");
        id
    }

    /// The card PDF export draws for a picture that cannot be read.
    fn missing(&mut self, [x, y, w, h]: [f32; 4], alpha: f32) {
        let fade = opacity(alpha);
        if let Some(card) = rect([x, y, w, h], &format!(r##" fill="#e9eef4"{fade}"##)) {
            self.out.push_str(&card);
            let dash = [x + w * 0.3, y + h * 0.47, w * 0.4, h * 0.06];
            self.out
                .push_str(&rect(dash, &format!(r##" fill="#a3b0c0"{fade}"##)).unwrap_or_default());
        }
    }

    fn picture(&mut self, href: &str, frame: [f32; 4], full: [f32; 4], alpha: f32) {
        let Some(clip) = rect(frame, "") else {
            return;
        };
        let cropped = full != frame;
        if cropped {
            self.clip(&clip);
        }
        let [x, y, w, h] = full.map(num);
        self.out.push_str(&format!(
            r#"<image x="{x}" y="{y}" width="{w}" height="{h}" preserveAspectRatio="none"{} href="{href}"/>"#,
            opacity(alpha)
        ));
        if cropped {
            self.out.push_str("</g>");
        }
    }

    fn layer(&mut self, pix: &tiny_skia::Pixmap, r: [f32; 4]) {
        if let Some(uri) = png_uri(pix) {
            self.picture(&uri, r, r, 1.);
        }
    }

    fn image(
        &mut self,
        part: &str,
        r: [f32; 4],
        crop: Option<CropRect>,
        alpha: f32,
        effects: &ImageEffects,
    ) {
        let deck = self.deck;
        let image = self
            .images
            .uris
            .entry(effects.key(part))
            .or_insert_with(|| image_uri(deck, part, effects))
            .clone();
        let Some((uri, px)) = image else {
            return self.missing(r, alpha);
        };
        match &effects.tile {
            Some(tile) => {
                // tile_rects lays the tiles on one grid, so the first defines the pattern.
                let [x, y, w, h] = render::tile_rects(r, tile, px)[0].map(num);
                let id = self.id('t');
                self.defs.push_str(&format!(
                    r#"<pattern id="{id}" patternUnits="userSpaceOnUse" x="{x}" y="{y}" width="{w}" height="{h}"><image width="{w}" height="{h}" preserveAspectRatio="none" href="{uri}"/></pattern>"#
                ));
                let fill = format!(r#" fill="url(#{id})"{}"#, opacity(alpha));
                self.out.push_str(&rect(r, &fill).unwrap_or_default());
            }
            None => match render::crop_box(r, crop) {
                Some(full) => self.picture(&uri, r, full, alpha),
                None => self.missing(r, alpha),
            },
        }
    }

    fn text(&mut self, runs: &[ShapedTextRun]) {
        for run in runs.iter().filter(|r| !r.glyphs.is_empty()) {
            let [x, y] = run.baseline;
            // The leftmost glyph, which is the last one in right-to-left runs.
            let left = run.glyphs.iter().map(|g| g.x).fold(f32::INFINITY, f32::min);
            let right = run.glyphs.iter().map(|g| g.x + g.w).fold(left, f32::max);
            let family = self
                .fonts
                .db()
                .face(run.font_id)
                .and_then(|f| f.families.first())
                .map(|(name, _)| name.replace(['\'', '\\', ';'], ""))
                .map_or_else(|| "sans-serif".to_owned(), |n| format!("'{n}', sans-serif"));
            let mut attrs = solid("fill", run.color);
            if run.bold {
                attrs.push_str(r#" font-weight="bold""#);
            }
            if run.italic {
                attrs.push_str(r#" font-style="italic""#);
            }
            if right > left && !run.text.trim().is_empty() {
                attrs.push_str(&format!(
                    r#" textLength="{}" lengthAdjust="spacing""#,
                    num(right - left)
                ));
            }
            self.out.push_str(&format!(
                r#"<text x="{}" y="{}" font-family="{}" font-size="{}"{attrs} xml:space="preserve">{}</text>"#,
                num(x + left),
                num(y + run.glyphs[0].y),
                esc(&family),
                num(run.size_pt),
                esc(&run.text)
            ));
            for (enabled, dy) in [(run.underline, 0.1), (run.strike, -0.3)] {
                if enabled && right > left {
                    let line = [
                        x + left,
                        y + dy * run.size_pt,
                        right - left,
                        run.size_pt / 18.,
                    ];
                    let line = rect(line, &solid("fill", run.color));
                    self.out.push_str(&line.unwrap_or_default());
                }
            }
        }
    }

    fn op(&mut self, op: &SceneOp) {
        match op {
            SceneOp::PushTransform(m) => {
                let m = m.map(num).join(" ");
                self.out
                    .push_str(&format!(r#"<g transform="matrix({m})">"#));
                self.open.push(true);
            }
            SceneOp::PushClip(_) | SceneOp::PushClipPath(_) => {
                let shape = match op {
                    SceneOp::PushClip(r) => rect(*r, ""),
                    SceneOp::PushClipPath(cmds) => {
                        path_data(cmds).map(|d| format!(r#"<path d="{d}"/>"#))
                    }
                    _ => unreachable!(),
                };
                // As in PDF export, an empty clip clips nothing.
                self.open.push(shape.is_some());
                if let Some(shape) = shape {
                    self.clip(&shape);
                }
            }
            SceneOp::PopClip | SceneOp::PopTransform => {
                if self.open.pop() == Some(true) {
                    self.out.push_str("</g>");
                }
            }
            SceneOp::FillPath {
                path,
                fill,
                even_odd,
            } => {
                if let Some(d) = path_data(path) {
                    if let Some(paint) = self.paint(fill, "fill") {
                        let rule = if *even_odd {
                            r#" fill-rule="evenodd""#
                        } else {
                            ""
                        };
                        self.out
                            .push_str(&format!(r#"<path d="{d}"{paint}{rule}/>"#));
                    }
                }
            }
            SceneOp::PatternFill {
                path,
                preset,
                fg,
                bg,
            } => {
                if let Some(d) = path_data(path) {
                    let id = self.pattern(preset, *fg, *bg);
                    self.out
                        .push_str(&format!(r#"<path d="{d}" fill="url(#{id})"/>"#));
                }
            }
            SceneOp::StrokePath {
                path,
                color,
                width_pt,
                dash,
                cap,
                join,
            } => {
                if let Some(d) = path_data(path) {
                    self.out.push_str(&format!(
                        r#"<path d="{d}" fill="none"{}{}/>"#,
                        solid("stroke", *color),
                        stroke_attrs(*width_pt, dash, *cap, *join)
                    ));
                }
            }
            SceneOp::GradientStroke {
                path,
                fill,
                width_pt,
                dash,
                cap,
                join,
            } => {
                if let Some(d) = path_data(path) {
                    if let Some(paint) = self.paint(fill, "stroke") {
                        self.out.push_str(&format!(
                            r#"<path d="{d}" fill="none"{paint}{}/>"#,
                            stroke_attrs(*width_pt, dash, *cap, *join)
                        ));
                    }
                }
            }
            // Soft bitmaps at 144 DPI, as in PDF export.
            SceneOp::EffectLayer { path, effect } => {
                if let Some((pix, r)) = render::effect_pixmap(path, effect, 2.) {
                    self.layer(&pix, r);
                }
            }
            SceneOp::FilteredGroup { .. } => {
                let swash = self
                    .images
                    .swash
                    .get_or_insert_with(cosmic_text::SwashCache::new);
                let media = &mut self.images.media;
                for (pix, r) in filtered_layers(op, self.deck, self.fonts, media, swash) {
                    self.layer(&pix, r);
                }
            }
            SceneOp::DrawImage {
                media_part,
                rect_pt,
                src_crop,
                opacity,
                effects,
            } => self.image(media_part, *rect_pt, *src_crop, *opacity, effects),
            SceneOp::DrawSvg {
                svg,
                rect_pt,
                src_crop,
                opacity,
            } => {
                // A nested image keeps the picture vector, and its ids, scripts and
                // external references apart from the slide.
                let empty = Arc::new(fontdb::Database::new());
                let full = render::crop_box(*rect_pt, *src_crop);
                match (render::svg_tree(svg, empty), full) {
                    (Some(_), Some(full)) if full[2] > 0. && full[3] > 0. => {
                        let uri = format!("data:image/svg+xml;base64,{}", base64(svg));
                        self.picture(&uri, *rect_pt, full, *opacity);
                    }
                    _ => self.missing(*rect_pt, *opacity),
                }
            }
            SceneOp::DrawText { runs, .. } => self.text(runs),
        }
    }
}

/// A slide as an `<svg>` element. `href` gives each link's URL, or drops it.
fn slide_svg(
    deck: &PptxDeck,
    fonts: &mut FontSystem,
    images: &mut Images,
    slide: &SlideInfo,
    prefix: &str,
    standalone: bool,
    href: &dyn Fn(&HyperlinkAction) -> Option<String>,
) -> Result<String> {
    let id = slide.slide_id;
    let inherit = deck.slide_resolved(id)?.slide;
    let shapes = deck.shapes(id)?;
    let scene = SlideScene::from_parts(deck, id, fonts, &inherit, &shapes)?;
    images.missing.merge(&scene.missing_glyphs);
    let alts = figure_alts(&scene, &shapes);
    let mut svg = SvgSlide {
        deck,
        fonts,
        images,
        prefix,
        ids: 0,
        defs: String::new(),
        out: String::new(),
        open: Vec::new(),
    };
    for (i, op) in scene.ops.iter().enumerate() {
        let alt = alts.get(&i).cloned().flatten();
        if let Some(alt) = &alt {
            let alt = esc(alt);
            svg.out.push_str(&format!(
                r#"<g role="img" aria-label="{alt}"><title>{alt}</title>"#
            ));
        }
        svg.op(op);
        if alt.is_some() {
            svg.out.push_str("</g>");
        }
    }
    for open in svg.open.drain(..).rev() {
        if open {
            svg.out.push_str("</g>");
        }
    }
    for link in &scene.links {
        let Some(url) = href(&link.target) else {
            continue;
        };
        let m = link.transform.map(num).join(" ");
        let hit = format!(r##" transform="matrix({m})" fill="#000" fill-opacity="0""##);
        if let Some(hit) = rect(link.rect_pt, &hit) {
            svg.out
                .push_str(&format!(r#"<a href="{}">{hit}</a>"#, esc(&url)));
        }
    }
    let [w, h] = [scene.width_pt, scene.height_pt].map(num);
    let title = esc(&slide_title(slide));
    let head = if standalone {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" width="{w}pt" height="{h}pt""#
        )
    } else {
        format!(r#"<svg class="canvas" viewBox="0 0 {w} {h}""#)
    };
    let defs = if svg.defs.is_empty() {
        String::new()
    } else {
        format!("<defs>{}</defs>", svg.defs)
    };
    Ok(format!(
        r#"{head} role="img" aria-label="{title}"><title>{title}</title>{defs}{}</svg>"#,
        svg.out
    ))
}

/// One SVG file per selected slide in `dir`, named by deck slide number, or the
/// file `dir` itself for one slide and an `.svg` path.
pub fn export_svg_slides(
    deck: &PptxDeck,
    dir: &Path,
    options: &ExportOptions,
) -> Result<SvgExportResult> {
    let slides = selected(deck, options)?;
    if slides.is_empty() {
        return Err(bad("Select at least one slide"));
    }
    let single = slides.len() == 1
        && dir
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("svg"));
    let name = |slide: &SlideInfo| format!("slide-{:03}.svg", slide.index + 1);
    let files: Vec<_> = slides
        .iter()
        .map(|slide| {
            if single {
                dir.to_owned()
            } else {
                dir.join(name(slide))
            }
        })
        .collect();
    let mut fonts = render::fonts::font_system();
    let mut images = Images::default();
    write_batch(&files, options.overwrite, !single, |i, tmp| {
        let href = |target: &HyperlinkAction| match link_target(target, i, &slides)? {
            Href::Url(url) => Some(url),
            Href::Slide(k) => Some(name(slides[k])),
        };
        let prefix = format!("s{}_", slides[i].index + 1);
        let svg = slide_svg(
            deck,
            &mut fonts,
            &mut images,
            slides[i],
            &prefix,
            true,
            &href,
        )?;
        tmp.write_all(svg.as_bytes())?;
        Ok(())
    })?;
    Ok(SvgExportResult {
        files,
        warnings: images.missing.warnings(),
    })
}

fn notes_html(body: &TextBody) -> String {
    let mut out = String::new();
    for para in &body.paragraphs {
        out.push_str("<p>");
        for run in &para.runs {
            if run.line_break {
                out.push_str("<br>");
                continue;
            }
            let bold = run.style.bold.or(para.style.bold) == Some(true);
            let italic = run.style.italic.or(para.style.italic) == Some(true);
            let text = esc(&run.text);
            out.push_str(&match (bold, italic) {
                (true, true) => format!("<strong><em>{text}</em></strong>"),
                (true, false) => format!("<strong>{text}</strong>"),
                (false, true) => format!("<em>{text}</em>"),
                (false, false) => text,
            });
        }
        out.push_str("</p>");
    }
    out
}

const STYLE: &str = "\
:root{color-scheme:light dark;--bg:#eef1f5;--fg:#1d2430;--card:#fff;--line:#c5ccd6}
@media (prefers-color-scheme:dark){:root{--bg:#14171c;--fg:#e4e8ee;--card:#1f242c;--line:#3a424e}}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--fg);font:15px/1.5 system-ui,sans-serif}
.bar{position:sticky;top:0;z-index:1;display:flex;gap:.5rem;align-items:center;justify-content:center;padding:.5rem;background:var(--bg)}
.bar button{font:inherit;padding:.25rem .8rem;border:1px solid var(--line);border-radius:6px;background:var(--card);color:inherit;cursor:pointer}
.bar output{min-width:5rem;text-align:center;font-variant-numeric:tabular-nums}
.slide{margin:1rem auto 2rem;width:min(96vw,calc((100vh - 6rem) * var(--aspect)))}
.canvas{display:block;width:100%;height:auto;background:#fff;box-shadow:0 1px 4px #0003}
.js .slide{display:none}
.js .slide.current{display:block}
.notes{display:none;margin-top:.75rem;padding:.5rem 1rem;background:var(--card);border-radius:6px}
.notes p{margin:.4rem 0}
.show-notes .notes{display:block}
@media print{.bar{display:none}.slide,.js .slide{display:block;width:100%;margin:0;break-after:page}.canvas{box-shadow:none}.notes{display:none}}
";

const SCRIPT: &str = "\
(()=>{const s=[...document.querySelectorAll('.slide')],c=document.getElementById('count'),t=document.getElementById('notes');let i=0;
document.documentElement.classList.add('js');
function show(n,keep){i=Math.max(0,Math.min(s.length-1,n));s.forEach((e,k)=>e.classList.toggle('current',k===i));c.textContent=(i+1)+' / '+s.length;if(!keep&&location.hash!=='#'+s[i].id)history.replaceState(null,'','#'+s[i].id);}
function fromHash(){const k=s.findIndex(e=>'#'+e.id===location.hash);show(k<0?i:k,true);}
document.getElementById('prev').onclick=()=>show(i-1);
document.getElementById('next').onclick=()=>show(i+1);
t.onclick=()=>t.setAttribute('aria-pressed',document.body.classList.toggle('show-notes'));
addEventListener('keydown',e=>{if(e.altKey||e.ctrlKey||e.metaKey)return;const k=e.key;
if(k==='ArrowRight'||k==='ArrowDown'||k==='PageDown'||k===' ')show(i+1);
else if(k==='ArrowLeft'||k==='ArrowUp'||k==='PageUp')show(i-1);
else if(k==='Home')show(0);else if(k==='End')show(s.length-1);else return;e.preventDefault();});
addEventListener('hashchange',fromHash);fromHash();})();
";

/// The selected slides as one self-contained HTML file of inline SVG, with notes.
pub fn export_html_deck(
    deck: &PptxDeck,
    output: &Path,
    options: &ExportOptions,
) -> Result<HtmlExportResult> {
    check_target(output, options.overwrite)?;
    let slides = selected(deck, options)?;
    if slides.is_empty() {
        return Err(bad("Select at least one slide"));
    }
    let title = deck
        .core_properties()
        .ok()
        .flatten()
        .and_then(|c| c.title)
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "Presentation".to_owned());
    let size = &deck.summary().slide_size;
    let aspect = size.cx_emu as f64 / size.cy_emu.max(1) as f64;
    let mut html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="generator" content="pptx v{}">
<title>{}</title>
<style>
{STYLE}</style>
</head>
<body style="--aspect:{aspect:.5}">
<nav class="bar" aria-label="Slides">
<button id="prev" type="button" aria-label="Previous slide">&#8249;</button>
<output id="count">1 / {}</output>
<button id="next" type="button" aria-label="Next slide">&#8250;</button>
<button id="notes" type="button" aria-pressed="false">Notes</button>
</nav>
<main>
"#,
        env!("CARGO_PKG_VERSION"),
        esc(&title),
        slides.len()
    );
    let mut fonts = render::fonts::font_system();
    let mut images = Images::default();
    for (i, slide) in slides.iter().enumerate() {
        let n = slide.index + 1;
        let href = |target: &HyperlinkAction| match link_target(target, i, &slides)? {
            Href::Url(url) => Some(url),
            Href::Slide(k) => Some(format!("#slide-{}", slides[k].index + 1)),
        };
        let prefix = format!("s{n}_");
        let svg = slide_svg(deck, &mut fonts, &mut images, slide, &prefix, false, &href)?;
        html.push_str(&format!(
            r#"<section class="slide" id="slide-{n}" data-slide-id="{}" aria-label="{}">
{svg}
"#,
            slide.slide_id,
            esc(&slide_title(slide))
        ));
        if let Some(notes) = deck.notes(slide.slide_id)? {
            let text = notes_html(&notes.body);
            if !crate::audit::plain(&notes.body).trim().is_empty() {
                html.push_str(&format!(
                    "<aside class=\"notes\" aria-label=\"Speaker notes\">{text}</aside>\n"
                ));
            }
        }
        html.push_str("</section>\n");
    }
    html.push_str(&format!(
        "</main>\n<script>\n{SCRIPT}</script>\n</body>\n</html>\n"
    ));
    write_atomic(output, html.as_bytes(), options.overwrite)?;
    Ok(HtmlExportResult {
        output_path: output.into(),
        slides: slides.len(),
        bytes: html.len(),
        warnings: images.missing.warnings(),
    })
}

#[test]
fn base64_matches_rfc_4648_vectors() {
    let cases = [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ];
    for (input, expected) in cases {
        assert_eq!(base64(input.as_bytes()), expected);
    }
    assert_eq!(base64(&[0xfb, 0xff]), "+/8=");
}
