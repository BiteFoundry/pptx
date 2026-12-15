//! Replay the same point-space display list used by Studio for both file formats.
use super::{ExportOptions, PdfExportResult, PdfLayout, PngExportResult};
use crate::{
    audit::plain,
    ops::{bad, OpsError, Result},
    render::{
        self, Color, ImageEffects, MediaCache, PathCmd, SceneFill, SceneOp, SlideScene, StrokeCap,
        StrokeJoin,
    },
};
use bitefoundry_pixel_ui::PixelSurface;
use bitefoundry_pptx::{
    CropRect, GraphicFrameKind, HyperlinkAction, Inheritance, PptxDeck, ShapeKind, ShapeNode,
    SlideInfo, TextBody,
};
use bitefoundry_runtime::desktop;
use cosmic_text::{fontdb, Attrs, Buffer, FontSystem, LayoutGlyph, Metrics, Shaping, SwashCache};
use krilla::{
    action::{Action, LinkAction},
    annotation::{LinkAnnotation, Target},
    color::rgb,
    destination::{Destination, XyzDestination},
    geom::{self, PathBuilder, Point, Rect, Size, Transform},
    image::Image,
    num::NormalizedF32,
    outline::{Outline, OutlineNode},
    page::PageSettings,
    paint::{
        Fill, FillRule, LineCap, LineJoin, LinearGradient, Paint, Pattern, RadialGradient, Stop,
        Stroke, StrokeDash,
    },
    surface::Surface,
    text::{Font, GlyphId, KrillaGlyph, Tag},
    Document,
};
use krilla_svg::{SurfaceExt, SvgSettings};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::NamedTempFile;

pub(super) fn selected<'a>(
    deck: &'a PptxDeck,
    options: &ExportOptions,
) -> Result<Vec<&'a SlideInfo>> {
    let slides = deck.slides();
    let keep = |s: &&SlideInfo| !(options.skip_hidden && s.hidden);
    let Some(ids) = &options.slide_ids else {
        return Ok(slides.iter().filter(keep).collect());
    };
    let mut by_id: HashMap<_, _> = slides.iter().map(|s| (s.slide_id, s)).collect();
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let slide = by_id
            .remove(id)
            .ok_or_else(|| bad(format!("Unknown or repeated slide ID {id}")))?;
        if keep(&slide) {
            out.push(slide);
        }
    }
    Ok(out)
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn check_target(path: &Path, overwrite: bool) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
        Ok(_) if !overwrite => Err(OpsError::Conflict(format!(
            "Output already exists: {}",
            path.display()
        ))),
        Ok(m) if !m.is_file() => Err(bad(format!("Expected a regular file: {}", path.display()))),
        Ok(_) => Ok(true),
    }
}

fn publish(tmp: NamedTempFile, path: &Path, replace: bool) -> io::Result<()> {
    if replace {
        tmp.persist(path)
    } else {
        tmp.persist_noclobber(path)
    }
    .map(|_| ())
    .map_err(|e| e.error)
}

pub(super) fn write_atomic(path: &Path, bytes: &[u8], overwrite: bool) -> Result<()> {
    let replace = check_target(path, overwrite)?;
    let mut tmp = NamedTempFile::new_in(parent(path))?;
    tmp.write_all(bytes)?;
    publish(tmp, path, replace)?;
    Ok(())
}

fn transform([a, b, c, d, e, f]: [f32; 6]) -> Transform {
    Transform::from_row(a, b, c, d, e, f)
}

fn path(cmds: &[PathCmd]) -> Option<geom::Path> {
    let mut p = PathBuilder::new();
    for &cmd in cmds {
        match cmd {
            PathCmd::MoveTo(x, y) => p.move_to(x, y),
            PathCmd::LineTo(x, y) => p.line_to(x, y),
            PathCmd::QuadTo(a, b, x, y) => p.quad_to(a, b, x, y),
            PathCmd::CubicTo(a, b, c, d, x, y) => p.cubic_to(a, b, c, d, x, y),
            PathCmd::Close => p.close(),
        }
    }
    p.finish()
}

fn rect([x, y, w, h]: [f32; 4]) -> Option<geom::Path> {
    if w <= 0. || h <= 0. || ![x, y, w, h].into_iter().all(f32::is_finite) {
        return None;
    }
    let mut p = PathBuilder::new();
    p.push_rect(Rect::from_xywh(x, y, w, h)?);
    p.finish()
}

fn normalized(v: f32) -> NormalizedF32 {
    NormalizedF32::new(v.clamp(0., 1.)).unwrap_or(NormalizedF32::ONE)
}

fn alpha(a: u8) -> NormalizedF32 {
    normalized(a as f32 / 255.)
}

fn solid([r, g, b, a]: Color) -> Fill {
    Fill {
        paint: rgb::Color::new(r, g, b).into(),
        opacity: alpha(a),
        ..Default::default()
    }
}

fn fill(ink: &SceneFill) -> Option<Fill> {
    let stops = match ink {
        SceneFill::Solid(c) => return Some(solid(*c)),
        SceneFill::LinearGradient { stops, .. } | SceneFill::RadialGradient { stops, .. } => stops,
    };
    if stops.len() < 2 {
        return stops.first().map(|s| solid(s.1));
    }
    let stops = stops
        .iter()
        .map(|&(t, [r, g, b, a])| Stop {
            offset: normalized(t),
            color: rgb::Color::new(r, g, b).into(),
            opacity: alpha(a),
        })
        .collect();
    let paint = match *ink {
        SceneFill::LinearGradient {
            start: [x1, y1],
            end: [x2, y2],
            ..
        } => LinearGradient {
            x1,
            y1,
            x2,
            y2,
            stops,
            transform: Transform::identity(),
            spread_method: Default::default(),
            anti_alias: true,
        }
        .into(),
        SceneFill::RadialGradient {
            center: [cx, cy],
            radius,
            ..
        } => RadialGradient {
            fx: cx,
            fy: cy,
            fr: 0.,
            cx,
            cy,
            cr: radius,
            stops,
            transform: Transform::identity(),
            spread_method: Default::default(),
            anti_alias: true,
        }
        .into(),
        SceneFill::Solid(_) => unreachable!(),
    };
    Some(Fill {
        paint,
        ..Default::default()
    })
}

fn stroke(
    paint: Paint,
    opacity: NormalizedF32,
    width: f32,
    dash: &Option<Vec<f32>>,
    cap: StrokeCap,
    join: StrokeJoin,
) -> Stroke {
    Stroke {
        paint,
        opacity,
        width,
        dash: dash.clone().map(|array| StrokeDash { array, offset: 0. }),
        line_cap: match cap {
            StrokeCap::Round => LineCap::Round,
            StrokeCap::Butt => LineCap::Butt,
            StrokeCap::Square => LineCap::Square,
        },
        line_join: match join {
            StrokeJoin::Round => LineJoin::Round,
            StrokeJoin::Miter => LineJoin::Miter,
            StrokeJoin::Bevel => LineJoin::Bevel,
        },
        ..Default::default()
    }
}

/// An `a:pattFill` tile as vector cells, 0.75 pt per pattern pixel as in the raster sink.
fn pattern(surface: &mut Surface<'_>, preset: &str, fg: Color, bg: Color) -> Pattern {
    const PX: f32 = 0.75;
    let mut builder = surface.stream_builder();
    let mut s = builder.surface();
    s.set_stroke(None);
    if let Some(r) = rect([0., 0., 8. * PX, 8. * PX]) {
        s.set_fill(Some(solid(bg)));
        s.draw_path(&r);
    }
    let mut cells = PathBuilder::new();
    for (row, bits) in render::pattern_bits(preset).into_iter().enumerate() {
        for col in (0..8).filter(|c| bits & (0x80 >> c) != 0) {
            if let Some(r) = Rect::from_xywh(col as f32 * PX, row as f32 * PX, PX, PX) {
                cells.push_rect(r);
            }
        }
    }
    if let Some(p) = cells.finish() {
        s.set_fill(Some(solid(fg)));
        s.draw_path(&p);
    }
    s.finish();
    Pattern {
        stream: builder.finish(),
        transform: Transform::identity(),
        width: 8. * PX,
        height: 8. * PX,
    }
}

struct PdfFonts {
    system: FontSystem,
    /// The embeddable faces, shared with SVG text.
    svg_db: Option<Arc<fontdb::Database>>,
    cache: HashMap<(fontdb::ID, u16), Font>,
    families: HashSet<String>,
    substituted: BTreeSet<String>,
}

impl PdfFonts {
    fn new(system: FontSystem) -> Result<Self> {
        let (locale, mut db) = system.into_locale_and_db();
        let excluded: Vec<_> = db
            .faces()
            .filter(|f| db.with_face_data(f.id, render::font_is_pdf_embeddable) != Some(true))
            .map(|f| f.id)
            .collect();
        for id in excluded {
            db.remove_face(id);
        }
        if db.faces().next().is_none() {
            return Err(bad(
                "Install a font that permits PDF embedding and subsetting, then export again",
            ));
        }
        let families = db
            .faces()
            .flat_map(|f| f.families.iter().map(|(name, _)| name.to_lowercase()))
            .collect();
        Ok(Self {
            system: FontSystem::new_with_locale_and_db(locale, db),
            svg_db: None,
            cache: HashMap::new(),
            families,
            substituted: BTreeSet::new(),
        })
    }

    // A restricted system face matters only if the selected slides request it.
    fn record_families(&mut self, inherit: &Inheritance, shapes: &[ShapeNode]) {
        for shape in shapes {
            let styles = inherit
                .placeholders
                .iter()
                .find(|p| p.shape_id == shape.id)
                .map_or(&inherit.default_style, |p| &p.styles);
            let mut check = |body: &TextBody| {
                for para in &body.paragraphs {
                    let base = &styles.levels[usize::from(para.level).min(8)];
                    for run in &para.runs {
                        let styles = [&run.style, &para.style, base];
                        let scripts = run
                            .text
                            .chars()
                            .filter(|ch| !ch.is_whitespace())
                            .map(|ch| match ch as u32 {
                                0x1100..=0x11ff | 0x3130..=0x318f | 0xac00..=0xd7ff => "Hang",
                                0x3040..=0x30ff => "Jpan",
                                0x3000..=0x303f
                                | 0x3400..=0x9fff
                                | 0xf900..=0xfaff
                                | 0x20000..=0x323af => "Hans",
                                _ => "Latn",
                            })
                            .collect::<HashSet<_>>();
                        for script in scripts {
                            let token = if script == "Latn" {
                                styles
                                    .iter()
                                    .find_map(|s| s.latin.as_deref())
                                    .unwrap_or("+mn-lt")
                            } else {
                                styles
                                    .iter()
                                    .find_map(|s| s.ea.as_deref())
                                    .unwrap_or("+mn-ea")
                            };
                            let name = if token.starts_with('+') {
                                inherit.theme.font(token, script).unwrap_or_default()
                            } else {
                                token
                            };
                            if !name.is_empty() && !self.families.contains(&name.to_lowercase()) {
                                self.substituted.insert(name.to_owned());
                            }
                        }
                    }
                }
            };
            match &shape.kind {
                ShapeKind::Group { children, .. } => self.record_families(inherit, children),
                ShapeKind::Shape {
                    text: Some(text), ..
                } => check(text),
                ShapeKind::GraphicFrame(GraphicFrameKind::Table(table)) => {
                    for cell in table.rows.iter().flat_map(|row| &row.cells) {
                        check(&cell.text);
                    }
                }
                _ => {}
            }
        }
    }

    fn glyphs(
        &mut self,
        surface: &mut Surface<'_>,
        [x, y]: [f32; 2],
        glyphs: &[LayoutGlyph],
        text: &str,
    ) -> Result<()> {
        let first = &glyphs[0];
        let size = first.font_size;
        let key = (first.font_id, first.font_weight.0);
        let font = match self.cache.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let font = self
                    .system
                    .db()
                    .with_face_data(key.0, |bytes, index| {
                        let coords = [(Tag::new(b"wght"), key.1 as f32)];
                        Font::new_variable(bytes.to_vec().into(), index, &coords)
                    })
                    .flatten()
                    .ok_or_else(|| bad(format!("Cannot embed font face {:?}", key.0)))?;
                entry.insert(font)
            }
        };
        // Scene text is a run substring, while cosmic-text offsets address its entire line.
        let base = glyphs.iter().map(|g| g.start).min().unwrap();
        let mut pen = first.x;
        let run: Vec<_> = glyphs
            .iter()
            .map(|g| {
                let offset = (g.x - pen) / size;
                pen += g.w;
                KrillaGlyph {
                    glyph_id: GlyphId::new(g.glyph_id.into()),
                    text_range: g.start - base..g.end - base,
                    x_advance: g.w / size,
                    y_advance: 0.,
                    x_offset: g.x_offset + offset,
                    y_offset: g.y_offset - g.y / size,
                    location: None,
                }
            })
            .collect();
        surface.draw_glyphs(
            Point::from_xy(x + first.x, y),
            &run,
            font.clone(),
            text,
            size,
            false,
        );
        Ok(())
    }

    fn label(
        &mut self,
        surface: &mut Surface<'_>,
        text: &str,
        [x, y, w, h]: [f32; 4],
        size: f32,
    ) -> Result<()> {
        let mut buffer = Buffer::new_empty(Metrics::new(size, size * 1.35));
        buffer.set_size(Some(w), None);
        buffer.set_text(text, &Attrs::new(), Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.system, false);
        let height = buffer
            .layout_runs()
            .last()
            .map_or(0., |l| l.line_top + l.line_height);
        let scale = (h / height).min(1.);
        surface.set_stroke(None);
        surface.set_fill(Some(solid([35, 42, 56, 255])));
        surface.push_transform(&Transform::from_row(scale, 0., 0., scale, x, y));
        let result = buffer.layout_runs().try_for_each(|line| {
            line.glyphs
                .chunk_by(|a, b| a.font_id == b.font_id)
                .try_for_each(|group| {
                    let start = group.iter().map(|g| g.start).min().unwrap();
                    let end = group.iter().map(|g| g.end).max().unwrap();
                    self.glyphs(surface, [0., line.line_y], group, &line.text[start..end])
                })
        });
        surface.pop();
        result
    }
}

fn image(deck: &PptxDeck, part: &str, effects: &ImageEffects) -> Option<Image> {
    if part.is_empty() {
        return None;
    }
    let bytes = deck.package().read_part(part).ok()?;
    // Krilla defers decoding until document finish. Validate the full stream
    // with the raster decoder's header and allocation limits first.
    let mut pix = render::decode(&bytes)?;
    if effects.recolors() {
        effects.recolor(&mut pix);
        Image::from_png(pix.encode_png().ok()?.into(), true).ok()
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        Image::from_jpeg(bytes.into(), true).ok()
    } else {
        Image::from_png(pix.encode_png().ok()?.into(), true).ok()
    }
}

fn draw_image(
    surface: &mut Surface<'_>,
    image: Option<Image>,
    r: [f32; 4],
    crop: Option<CropRect>,
    opacity: f32,
) {
    let [x, y, w, h] = r;
    let Some(frame) = rect(r) else {
        return;
    };
    let Some(image) = image else {
        surface.set_stroke(None);
        surface.set_fill(Some(solid([233, 238, 244, 255])));
        surface.draw_path(&frame);
        if let Some(dash) = rect([x + w * 0.3, y + h * 0.47, w * 0.4, h * 0.06]) {
            surface.set_fill(Some(solid([163, 176, 192, 255])));
            surface.draw_path(&dash);
        }
        return;
    };
    let c = crop.unwrap_or_default();
    let [l, t, right, bottom] = [c.left, c.top, c.right, c.bottom].map(|v| v as f32 / 100000.);
    let Some(size) = Size::from_wh(w / (1. - l - right), h / (1. - t - bottom)) else {
        return;
    };
    surface.push_clip_path(&frame, &FillRule::NonZero);
    surface.push_transform(&Transform::from_translate(
        x - l * size.width(),
        y - t * size.height(),
    ));
    surface.push_opacity(normalized(opacity));
    surface.draw_image(image, size);
    surface.pop();
    surface.pop();
    surface.pop();
}

fn replay(
    surface: &mut Surface<'_>,
    scene: &SlideScene,
    deck: &PptxDeck,
    fonts: &mut PdfFonts,
    images: &mut HashMap<String, Option<Image>>,
) -> Result<()> {
    // Surface requires balanced pushes, even when a resource fails to load.
    let mut pushed = Vec::new();
    let result = scene.ops.iter().try_for_each(|op| {
        match op {
            SceneOp::PushTransform(m) => {
                surface.push_transform(&transform(*m));
                pushed.push(true);
            }
            SceneOp::PushClip(_) | SceneOp::PushClipPath(_) => {
                let clip = match op {
                    SceneOp::PushClip(r) => rect(*r),
                    SceneOp::PushClipPath(cmds) => path(cmds),
                    _ => unreachable!(),
                };
                pushed.push(clip.is_some());
                if let Some(p) = clip {
                    surface.push_clip_path(&p, &FillRule::NonZero);
                }
            }
            SceneOp::PopClip | SceneOp::PopTransform => {
                if pushed.pop() == Some(true) {
                    surface.pop();
                }
            }
            SceneOp::FillPath {
                path: cmds,
                fill: ink,
                even_odd,
            } => {
                if let (Some(p), Some(mut f)) = (path(cmds), fill(ink)) {
                    if *even_odd {
                        f.rule = FillRule::EvenOdd;
                    }
                    surface.set_stroke(None);
                    surface.set_fill(Some(f));
                    surface.draw_path(&p);
                }
            }
            SceneOp::StrokePath {
                path: cmds,
                color,
                width_pt,
                dash,
                cap,
                join,
            } => {
                if let Some(p) = path(cmds) {
                    let paint = solid(*color).paint;
                    surface.set_fill(None);
                    surface.set_stroke(Some(stroke(
                        paint,
                        alpha(color[3]),
                        *width_pt,
                        dash,
                        *cap,
                        *join,
                    )));
                    surface.draw_path(&p);
                }
            }
            SceneOp::GradientStroke {
                path: cmds,
                fill: ink,
                width_pt,
                dash,
                cap,
                join,
            } => {
                if let (Some(p), Some(f)) = (path(cmds), fill(ink)) {
                    surface.set_fill(None);
                    surface.set_stroke(Some(stroke(
                        f.paint, f.opacity, *width_pt, dash, *cap, *join,
                    )));
                    surface.draw_path(&p);
                }
            }
            SceneOp::PatternFill {
                path: cmds,
                preset,
                fg,
                bg,
            } => {
                if let Some(p) = path(cmds) {
                    let paint = pattern(surface, preset, *fg, *bg).into();
                    surface.set_stroke(None);
                    surface.set_fill(Some(Fill {
                        paint,
                        ..Default::default()
                    }));
                    surface.draw_path(&p);
                }
            }
            SceneOp::EffectLayer { path: cmds, effect } => {
                // 144 DPI, as the effect is a soft bitmap in PowerPoint's own PDFs too.
                if let Some((pix, r)) = render::effect_pixmap(cmds, effect, 2.) {
                    let image = pix
                        .encode_png()
                        .ok()
                        .and_then(|png| Image::from_png(png.into(), true).ok());
                    if image.is_some() {
                        draw_image(surface, image, r, None, 1.);
                    }
                }
            }
            SceneOp::FilteredGroup {
                rect_pt,
                outline,
                soft_edge_pt,
                reflection,
                ops,
            } => {
                let mut media = MediaCache::default();
                let mut swash = SwashCache::new();
                let mut hasher = std::hash::DefaultHasher::new();
                std::hash::Hasher::write(&mut hasher, deck.package().source_bytes());
                if let Some((layer, s, reflected)) = render::raster::rasterize_filtered_group(
                    *rect_pt,
                    outline,
                    *soft_edge_pt,
                    reflection.as_ref(),
                    ops,
                    2.,
                    deck,
                    std::hash::Hasher::finish(&hasher),
                    &mut media,
                    &mut fonts.system,
                    &mut swash,
                ) {
                    let mut emit = |pix: tiny_skia::Pixmap, [x, y]: [f32; 2]| {
                        let r = [x, y, pix.width() as f32 / s, pix.height() as f32 / s];
                        if let Some(img) = pix
                            .encode_png()
                            .ok()
                            .and_then(|png| Image::from_png(png.into(), true).ok())
                        {
                            draw_image(surface, Some(img), r, None, 1.);
                        }
                    };
                    if let Some((rpix, rr)) = reflected {
                        emit(rpix, [rr[0], rr[1]]);
                    }
                    emit(layer, [rect_pt[0], rect_pt[1]]);
                }
            }
            SceneOp::DrawImage {
                media_part,
                rect_pt,
                src_crop,
                opacity,
                effects,
            } => {
                let image = images
                    .entry(effects.key(media_part))
                    .or_insert_with(|| image(deck, media_part, effects))
                    .clone();
                match (&effects.tile, image) {
                    (Some(tile), Some(img)) => {
                        if let Some(frame) = rect(*rect_pt) {
                            let (w, h) = img.size();
                            surface.push_clip_path(&frame, &FillRule::NonZero);
                            for r in render::tile_rects(*rect_pt, tile, [w, h]) {
                                draw_image(surface, Some(img.clone()), r, None, *opacity);
                            }
                            surface.pop();
                        }
                    }
                    (_, image) => draw_image(surface, image, *rect_pt, *src_crop, *opacity),
                }
            }
            SceneOp::DrawSvg {
                svg,
                rect_pt,
                src_crop,
                opacity,
            } => {
                let db = fonts
                    .svg_db
                    .get_or_insert_with(|| Arc::new(fonts.system.db().clone()))
                    .clone();
                let full = render::crop_box(*rect_pt, *src_crop)
                    .and_then(|[x, y, w, h]| Some((x, y, Size::from_wh(w, h)?)));
                match (render::svg_tree(svg, db), full, rect(*rect_pt)) {
                    (Some(tree), Some((x, y, size)), Some(frame)) => {
                        surface.push_clip_path(&frame, &FillRule::NonZero);
                        surface.push_transform(&Transform::from_translate(x, y));
                        surface.push_opacity(normalized(*opacity));
                        surface.draw_svg(&tree, size, SvgSettings::default());
                        surface.pop();
                        surface.pop();
                        surface.pop();
                    }
                    _ => draw_image(surface, None, *rect_pt, None, *opacity),
                }
            }
            SceneOp::DrawText { runs, .. } => {
                surface.set_stroke(None);
                for run in runs.iter().filter(|r| !r.glyphs.is_empty()) {
                    surface.set_fill(Some(solid(run.color)));
                    fonts.glyphs(surface, run.baseline, &run.glyphs, &run.text)?;
                    let [x, y] = run.baseline;
                    let left = run.glyphs[0].x;
                    let right = run.glyphs.iter().map(|g| g.x + g.w).fold(left, f32::max);
                    for (enabled, dy) in [(run.underline, 0.1), (run.strike, -0.3)] {
                        if enabled && right > left {
                            if let Some(p) = rect([
                                x + left,
                                y + dy * run.size_pt,
                                right - left,
                                run.size_pt / 18.,
                            ]) {
                                surface.draw_path(&p);
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    });
    for _ in pushed.into_iter().filter(|v| *v) {
        surface.pop();
    }
    result
}

fn tile(layout: PdfLayout, slot: usize, w: f32, h: f32) -> Transform {
    if layout == PdfLayout::Deck {
        return Transform::identity();
    }
    let cols = if matches!(layout, PdfLayout::Handout4 | PdfLayout::Handout6) {
        2
    } else {
        1
    };
    let rows = if layout == PdfLayout::Handout6 { 3 } else { 2 };
    let (cw, ch) = (564. / cols as f32, 744. / rows as f32);
    let scale = ((cw - 16.) / w).min((ch - 28.) / h);
    let x = 24. + (slot % cols) as f32 * cw + (cw - w * scale) / 2.;
    let y = 24. + (slot / cols) as f32 * ch + (ch - 16. - h * scale) / 2.;
    Transform::from_row(scale, 0., 0., scale, x, y)
}

pub fn export_pdf(
    deck: &PptxDeck,
    output: &Path,
    options: &ExportOptions,
) -> Result<PdfExportResult> {
    check_target(output, options.overwrite)?;
    let slides = selected(deck, options)?;
    if slides.is_empty() {
        return Err(bad("Select at least one slide"));
    }
    let layout = options.layout;
    let per_page = match layout {
        PdfLayout::Deck | PdfLayout::Notes => 1,
        PdfLayout::Handout2 => 2,
        PdfLayout::Handout3 => 3,
        PdfLayout::Handout4 => 4,
        PdfLayout::Handout6 => 6,
    };
    let size = &deck.summary().slide_size;
    let (w, h) = (size.cx_emu as f32 / 12700., size.cy_emu as f32 / 12700.);
    if Size::from_wh(w, h).is_none() {
        return Err(bad("Invalid slide dimensions"));
    }
    let (pw, ph) = if layout == PdfLayout::Deck {
        (w, h)
    } else {
        (612., 792.)
    };
    let mut fonts = PdfFonts::new(FontSystem::new())?;
    let mut images = HashMap::new();
    let mut doc = Document::new();
    let mut outline = Outline::new();
    let targets: HashMap<_, _> = slides
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let t = tile(layout, i % per_page, w, h);
            (
                s.slide_id,
                XyzDestination::new(i / per_page, Point::from_xy(t.tx(), t.ty())),
            )
        })
        .collect();
    for chunk in slides.chunks(per_page) {
        let mut page = doc.start_page_with(
            PageSettings::from_wh(pw, ph).ok_or_else(|| bad("Invalid page size"))?,
        );
        let mut surface = page.surface();
        let mut links = Vec::new();
        for (slot, slide) in chunk.iter().enumerate() {
            let id = slide.slide_id;
            let number = slide.index + 1;
            let title = slide
                .title
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Slide {number}"));
            outline.push_child(OutlineNode::new(title, targets[&id].clone()));
            let inherit = deck.slide_resolved(id)?.slide;
            let shapes = deck.shapes(id)?;
            fonts.record_families(&inherit, &shapes);
            let scene = SlideScene::from_parts(deck, id, &mut fonts.system, &inherit, &shapes)?;
            let tx = tile(layout, slot, w, h);
            let frame = rect([0., 0., w, h]).ok_or_else(|| bad("Invalid slide dimensions"))?;
            surface.push_transform(&tx);
            surface.push_clip_path(&frame, &FillRule::NonZero);
            let result = replay(&mut surface, &scene, deck, &mut fonts, &mut images);
            surface.pop();
            if layout != PdfLayout::Deck {
                surface.set_fill(None);
                surface.set_stroke(Some(Stroke {
                    paint: rgb::Color::new(146, 155, 169).into(),
                    width: 0.7 / tx.sx(),
                    ..Default::default()
                }));
                surface.draw_path(&frame);
            }
            surface.pop();
            result?;
            if layout == PdfLayout::Notes {
                if let Some(notes) = deck.notes(id)? {
                    fonts.label(
                        &mut surface,
                        &plain(&notes.body),
                        [32., 404., 548., 356.],
                        12.,
                    )?;
                }
            } else if per_page > 1 {
                fonts.label(
                    &mut surface,
                    &number.to_string(),
                    [tx.tx(), tx.ty() + h * tx.sy() + 3., 100., 16.],
                    10.,
                )?;
            }
            for link in scene.links {
                let target = match link.target {
                    HyperlinkAction::External(url) => {
                        Target::Action(Action::Link(LinkAction::new(url)))
                    }
                    HyperlinkAction::SlideJump {
                        target_slide_id, ..
                    } => {
                        let Some(dest) = targets.get(&target_slide_id) else {
                            continue;
                        };
                        Target::Destination(Destination::Xyz(dest.clone()))
                    }
                    HyperlinkAction::Builtin(_) => continue,
                };
                let [x, y, w, h] = link.rect_pt;
                if let Some(bounds) = Rect::from_xywh(x, y, w, h)
                    .and_then(|r| r.transform(transform(link.transform)))
                    .and_then(|r| r.transform(tx))
                {
                    links.push(LinkAnnotation::new(bounds, target));
                }
            }
        }
        drop(surface);
        for link in links {
            page.add_annotation(link.into());
        }
    }
    doc.set_outline(outline);
    let bytes = doc.finish().map_err(bad)?;
    write_atomic(output, &bytes, options.overwrite)?;
    Ok(PdfExportResult {
        output_path: output.into(),
        pages: slides.len().div_ceil(per_page),
        bytes: bytes.len(),
        layout,
        substituted_fonts: fonts.substituted.into_iter().collect(),
    })
}

const MAX_RGBA: u32 = 128 * 1024 * 1024;

fn band_rows(width: u32, height: u32) -> Result<u32> {
    if width == 0 || height == 0 || width > MAX_RGBA / 4 {
        return Err(bad("Invalid PNG dimensions. Choose a different DPI"));
    }
    let rows = MAX_RGBA / 4 / width;
    Ok(if height > rows {
        rows.min(1024)
    } else {
        height
    })
}

struct Raster<'a> {
    deck: &'a PptxDeck,
    media: MediaCache,
    fonts: FontSystem,
    swash: SwashCache,
}

impl<'a> Raster<'a> {
    fn new(deck: &'a PptxDeck) -> Self {
        Self {
            deck,
            media: MediaCache::new(),
            fonts: FontSystem::new(),
            swash: SwashCache::new(),
        }
    }

    fn encode(
        &mut self,
        out: impl Write,
        id: u32,
        width: u32,
        height: u32,
        rows: u32,
    ) -> Result<()> {
        let scene = SlideScene::build(self.deck, id, &mut self.fonts)?;
        let mut encoder = png::Encoder::new(out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().map_err(bad)?;
        let mut stream = writer.stream_writer().map_err(bad)?;
        for y in (0..height).step_by(rows as usize) {
            let h = rows.min(height - y);
            let mut pix = tiny_skia::Pixmap::new(width, h)
                .ok_or_else(|| bad("Invalid PNG band dimensions"))?;
            render::render_scene_to_surface(
                &scene,
                self.deck,
                0,
                &mut self.media,
                &mut self.fonts,
                &mut self.swash,
                &mut PixelSurface::new(pix.data_mut(), width, h),
                [0., -(y as f32), width as f32, height as f32],
            );
            stream.write_all(&pix.take_demultiplied())?;
        }
        stream.finish().map_err(bad)?;
        writer.finish().map_err(bad)
    }
}

fn backup(path: &Path) -> Result<NamedTempFile> {
    let mut tmp = NamedTempFile::new_in(parent(path))?;
    io::copy(&mut fs::File::open(path)?, &mut tmp)?;
    Ok(tmp)
}

fn publish_batch(
    files: &[PathBuf],
    staged: Vec<NamedTempFile>,
    mut backups: Vec<Option<NamedTempFile>>,
) -> Result<()> {
    for (i, (path, tmp)) in files.iter().zip(staged).enumerate() {
        if let Err(e) = publish(tmp, path, backups[i].is_some()) {
            let mut failures = Vec::new();
            for (dst, original) in files[..i].iter().zip(backups.drain(..i)).rev() {
                if let Some(old) = original {
                    if let Err(err) = old.persist(dst) {
                        // Keep the only remaining copy if the destination itself is unavailable.
                        let mut file = err.file;
                        file.disable_cleanup(true);
                        failures.push(format!(
                            "{}: {} (backup: {})",
                            dst.display(),
                            err.error,
                            file.path().display()
                        ));
                    }
                } else if let Err(why) = fs::remove_file(dst) {
                    failures.push(format!("{}: {why}", dst.display()));
                }
            }
            if failures.is_empty() {
                return Err(e.into());
            }
            return Err(bad(format!(
                "{e}. Restore failed for {}",
                failures.join(", ")
            )));
        }
    }
    Ok(())
}

pub fn export_pngs(
    deck: &PptxDeck,
    output_dir: &Path,
    options: &ExportOptions,
) -> Result<PngExportResult> {
    let slides = selected(deck, options)?;
    if slides.is_empty() {
        return Err(bad("Select at least one slide"));
    }
    let dpi = options.dpi;
    if !(1..=600).contains(&dpi) {
        return Err(bad("PNG dpi must be 1..=600"));
    }
    let size = &deck.summary().slide_size;
    let px = |emu: i64| (emu as f64 / 914400. * dpi as f64).round() as u32;
    let (width_px, height_px) = (px(size.cx_emu), px(size.cy_emu));
    if width_px > 16_384
        || height_px > 16_384
        || u64::from(width_px) * u64::from(height_px) > 64_000_000
    {
        return Err(bad(
            "PNG exceeds 16384 pixels per side or 64000000 pixels total; lower dpi",
        ));
    }
    let rows = band_rows(width_px, height_px)?;
    let single = slides.len() == 1
        && output_dir
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("png"));
    let files: Vec<_> = (1..=slides.len())
        .map(|n| {
            if single {
                output_dir.to_owned()
            } else {
                output_dir.join(format!("slide-{n:03}.png"))
            }
        })
        .collect();
    // Numbered paths are unique by construction. Existing hard links may alias.
    let mut identities = HashSet::new();
    let mut existing = Vec::new();
    for path in &files {
        let exists = check_target(path, options.overwrite)?;
        if exists && !identities.insert(same_file::Handle::from_path(path)?) {
            return Err(bad("Duplicate PNG destination"));
        }
        existing.push(exists);
    }
    drop(identities);
    let dir = parent(&files[0]);
    let create_dir = !single && !dir.try_exists()?;
    if create_dir {
        fs::create_dir_all(dir)?;
    }
    let result = (|| {
        let mut raster = Raster::new(deck);
        let mut staged = Vec::new();
        for slide in slides {
            let mut tmp = NamedTempFile::new_in(dir)?;
            raster.encode(&mut tmp, slide.slide_id, width_px, height_px, rows)?;
            staged.push(tmp);
        }
        let backups = files
            .iter()
            .zip(existing)
            .map(|(path, exists)| exists.then(|| backup(path)).transpose())
            .collect::<Result<_>>()?;
        publish_batch(&files, staged, backups)
    })();
    if result.is_err() && create_dir {
        let _ = fs::remove_dir(dir);
    }
    result?;
    Ok(PngExportResult {
        files,
        dpi,
        width_px,
        height_px,
    })
}

/// Keep the file available for asynchronous print handlers after the CLI exits.
pub fn print_deck_pdf(deck: &PptxDeck, options: &ExportOptions) -> Result<PathBuf> {
    let dir = std::env::temp_dir().join("pptx-cli-print");
    let pdf = spool_pdf(deck, options, &dir)?;
    desktop::print_pdf(&pdf).map_err(bad)?;
    Ok(pdf)
}

fn spool_pdf(deck: &PptxDeck, options: &ExportOptions, dir: &Path) -> Result<PathBuf> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(dir)?;
    if !fs::symlink_metadata(dir)?.is_dir() {
        return Err(bad("Invalid print spool directory"));
    }
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("pptx-print-")
            && name.ends_with(".pdf")
            && entry.metadata().is_ok_and(|m| {
                m.is_file()
                    && m.modified().is_ok_and(|t| {
                        t.elapsed()
                            .is_ok_and(|age| age > std::time::Duration::from_secs(3600))
                    })
            })
        {
            let _ = fs::remove_file(entry.path());
        }
    }
    let path = tempfile::Builder::new()
        .prefix("pptx-print-")
        .suffix(".pdf")
        .tempfile_in(dir)?
        .into_temp_path();
    export_pdf(
        deck,
        &path,
        &ExportOptions {
            overwrite: true,
            ..options.clone()
        },
    )?;
    path.keep().map_err(|e| e.error.into())
}

#[test]
fn spool_survives_return_and_expires_only_old_print_jobs() -> anyhow::Result<()> {
    use std::time::{Duration, SystemTime};
    let dir = tempfile::tempdir()?;
    let deck = PptxDeck::blank()?;
    let spool = || spool_pdf(&deck, &Default::default(), dir.path());
    let first = spool()?;
    assert!(first
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("pptx-print-"));
    assert!(fs::read(&first)?.starts_with(b"%PDF-"));
    let old = SystemTime::now() - Duration::from_secs(3700);
    let unrelated = dir.path().join("other.pdf");
    fs::File::create(&unrelated)?.set_modified(old)?;
    let expired = dir.path().join("pptx-print-old.pdf");
    fs::File::create(&expired)?.set_modified(old)?;
    let second = spool()?;
    assert_ne!(first, second);
    assert!(first.exists() && second.exists() && unrelated.exists() && !expired.exists());
    Ok(())
}

#[test]
fn raster_backends_encode_in_memory() -> anyhow::Result<()> {
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.write_header()?.write_image_data(&[255; 4])?;
    let image = krilla::image::Image::from_png(png.into(), true).map_err(bad)?;
    let mut doc = krilla::Document::new();
    let mut page = doc.start_page();
    page.surface()
        .draw_image(image, krilla::geom::Size::from_wh(1., 1.).unwrap());
    page.finish();
    assert!(doc.finish()?.starts_with(b"%PDF-"));
    Ok(())
}

#[test]
fn empty_font_database_reports_how_to_enable_pdf() {
    let system = FontSystem::new_with_locale_and_db("en-US".into(), fontdb::Database::new());
    let Err(e) = PdfFonts::new(system) else {
        panic!("accepted an empty font database")
    };
    assert!(e.to_string().contains("Install a font"));
}

#[test]
fn rollback_restores_existing_and_removes_new_png() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let files = ["existing.png", "new.png", "blocked.png"].map(|name| dir.path().join(name));
    fs::write(&files[0], b"original")?;
    let backups = vec![Some(backup(&files[0])?), None, None];
    let staged = files
        .iter()
        .map(|_| NamedTempFile::new_in(dir.path()))
        .collect::<io::Result<Vec<_>>>()?;
    // A competing file appears after preflight, making the third publish fail.
    fs::write(&files[2], b"other")?;
    assert!(publish_batch(&files, staged, backups).is_err());
    assert_eq!(fs::read(&files[0])?, b"original");
    assert!(!files[1].exists());
    assert_eq!(fs::read(&files[2])?, b"other");
    assert_eq!(fs::read_dir(dir.path())?.count(), 2);
    Ok(())
}

#[test]
fn streaming_bands_match_single_frame() -> anyhow::Result<()> {
    assert_eq!(band_rows(8192, 4096)?, 4096);
    assert!(band_rows(8192, 4097)? < 4097);
    let deck = PptxDeck::open("tests/fixtures/deck_kr.pptx")?;
    let mut raster = Raster::new(&deck);
    let mut encode = |rows| -> anyhow::Result<_> {
        let mut bytes = Vec::new();
        raster.encode(&mut bytes, deck.slides()[0].slide_id, 320, 180, rows)?;
        Ok(image::load_from_memory(&bytes)?.into_rgba8())
    };
    let reference = encode(180)?;
    let banded = encode(13)?;
    assert_eq!(banded.dimensions(), reference.dimensions());
    assert!(reference.pixels().eq(banded.pixels()));
    Ok(())
}
