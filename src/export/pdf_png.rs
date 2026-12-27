//! Replay the same point-space display list used by Studio for both file formats.
use super::{ExportOptions, PaperSize, PdfExportResult, PdfLayout, PngExportResult, SheetGrid};
use crate::{
    ops::{bad, OpsError, Result},
    render::{
        self,
        fonts::{font_system, MissingGlyphs, RenderWarning},
        Color, ImageEffects, MediaCache, PathCmd, SceneFill, SceneOp, SlideScene, StrokeCap,
        StrokeJoin,
    },
};
use bitefoundry_media::contact_sheet::{
    encode_contact_sheet_streaming, ContactSheetLayout, ContactSheetOptions, GridCols,
    DEFAULT_BAND_BUDGET_BYTES,
};
use bitefoundry_pixel_ui::PixelSurface;
use bitefoundry_pptx::{
    BulletSpec, CropRect, FillSpec, GraphicFrameKind, HyperlinkAction, Inheritance, PptxDeck,
    SectionInfo, ShapeKind, ShapeNode, SlideInfo, TextBody,
};
use bitefoundry_runtime::desktop;
use cosmic_text::{
    fontdb, Attrs, Buffer, Family, FontSystem, LayoutGlyph, Metrics, Shaping, Style, SwashCache,
    Weight,
};
use krilla::{
    action::{Action, LinkAction},
    annotation::{LinkAnnotation, Target},
    color::rgb,
    configure::{ConfigurationBuilder, PdfVersion},
    destination::{Destination, XyzDestination},
    geom::{self, PathBuilder, Point, Rect, Size, Transform},
    image::Image,
    metadata::{DateTime, Metadata},
    num::NormalizedF32,
    outline::{Outline, OutlineNode},
    page::PageSettings,
    paint::{
        Fill, FillRule, LineCap, LineJoin, LinearGradient, Paint, Pattern, RadialGradient, Stop,
        Stroke, StrokeDash,
    },
    surface::Surface,
    tagging::{self, Artifact, ArtifactType, ContentTag, Node, SpanTag, TagGroup, TagTree},
    text::{Font, GlyphId, KrillaGlyph, Tag},
    Document, SerializeSettings,
};
use krilla_svg::{SurfaceExt, SvgSettings};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    io::{self, Write},
    num::NonZeroU16,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::NamedTempFile;

pub(crate) fn selected<'a>(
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

pub(super) fn check_target(path: &Path, overwrite: bool) -> Result<bool> {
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

pub(crate) fn write_atomic(path: &Path, bytes: &[u8], overwrite: bool) -> Result<()> {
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
    /// The font database shared with SVG text, and its face count when copied.
    svg_db: Option<(usize, Arc<fontdb::Database>)>,
    /// Each face, and whether it may be embedded. Deck-embedded faces are not
    /// filtered like system faces, so restricted ones are drawn as outlines.
    cache: HashMap<(fontdb::ID, u16), (Font, bool)>,
    /// Lowercase families of the embeddable faces, and the face count they cover.
    families: HashSet<String>,
    known: usize,
    substituted: BTreeSet<String>,
    missing: MissingGlyphs,
    /// Whether each face may be embedded, read once per face.
    embeddable: HashMap<fontdb::ID, bool>,
    /// Raster state of filtered groups, kept apart from `svg_db`.
    media: MediaCache,
    swash: SwashCache,
}

/// Whether face `id` of `db` may be embedded in a PDF, by `memo` once read.
fn embeddable(memo: &mut HashMap<fontdb::ID, bool>, db: &fontdb::Database, id: fontdb::ID) -> bool {
    *memo
        .entry(id)
        .or_insert_with(|| db.with_face_data(id, render::font_is_pdf_embeddable) == Some(true))
}

impl PdfFonts {
    fn new(system: FontSystem) -> Result<Self> {
        let (locale, mut db) = system.into_locale_and_db();
        let mut memo = HashMap::new();
        let excluded: Vec<_> = db
            .faces()
            .filter(|f| !embeddable(&mut memo, &db, f.id))
            .map(|f| f.id)
            .collect();
        for id in excluded {
            db.remove_face(id);
        }
        if db.faces().next().is_none() {
            return Err(bad(
                "Install a font that permits PDF embedding and subsetting, or start pptx with --font-dir DIR or BITEFOUNDRY_FONT_DIR, then export again",
            ));
        }
        let families = db
            .faces()
            .flat_map(|f| f.families.iter().map(|(name, _)| name.to_lowercase()))
            .collect();
        Ok(Self {
            known: db.len(),
            system: FontSystem::new_with_locale_and_db(locale, db),
            svg_db: None,
            cache: HashMap::new(),
            families,
            substituted: BTreeSet::new(),
            missing: MissingGlyphs::default(),
            embeddable: memo,
            media: MediaCache::new(),
            swash: SwashCache::new(),
        })
    }

    /// Count the embeddable faces a deck brings as installed, once a scene has loaded them.
    fn learn_deck_faces(&mut self) {
        let db = self.system.db();
        if db.len() == self.known {
            return;
        }
        self.known = db.len();
        let memo = &mut self.embeddable;
        let deck: Vec<_> = db
            .faces()
            .filter(|f| matches!(f.source, fontdb::Source::Binary(_)))
            .filter(|f| embeddable(memo, db, f.id))
            .flat_map(|f| f.families.iter().map(|(name, _)| name.to_lowercase()))
            .collect();
        self.families.extend(deck);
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
                        let lang = styles.iter().find_map(|s| s.lang.as_deref());
                        // The same script routing as text layout: digits and
                        // punctuation alone take the Latin font.
                        let mut scripts = run
                            .text
                            .chars()
                            .filter_map(|ch| render::text_layout::script(ch, lang))
                            .collect::<HashSet<_>>();
                        if scripts.is_empty() && run.text.chars().any(|ch| !ch.is_whitespace()) {
                            scripts.insert("Latn");
                        }
                        for script in scripts {
                            let east = matches!(script, "Hang" | "Jpan" | "Hans" | "Hant");
                            let token = styles
                                .iter()
                                .find_map(|s| match script {
                                    "Latn" => s.latin.as_deref(),
                                    _ if east => s.ea.as_deref(),
                                    _ => s.cs.as_deref(),
                                })
                                .unwrap_or(match script {
                                    "Latn" => "+mn-lt",
                                    _ if east => "+mn-ea",
                                    _ => "+mn-cs",
                                });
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
        let (font, embed) = match self.cache.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let db = self.system.db();
                let (font, embed) = db
                    .with_face_data(key.0, |bytes, index| {
                        let coords = [(Tag::new(b"wght"), key.1 as f32)];
                        let font = Font::new_variable(bytes.to_vec().into(), index, &coords)?;
                        Some((font, render::font_is_pdf_embeddable(bytes, index)))
                    })
                    .flatten()
                    .ok_or_else(|| bad(format!("Cannot embed font face {:?}", key.0)))?;
                if !embed {
                    let family = db.face(key.0).and_then(|f| f.families.first());
                    self.substituted
                        .extend(family.map(|(name, _)| name.clone()));
                }
                entry.insert((font, embed))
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
            !*embed,
        );
        Ok(())
    }

    /// Speaker notes as styled lines `width` points wide, from the top of the notes.
    fn note_lines(&mut self, body: &TextBody, inherit: &Inheritance, width: f32) -> Vec<NoteLine> {
        const INK: Color = [35, 42, 56, 255];
        let mut lines = Vec::new();
        let mut y = 0.;
        let mut numbers: HashMap<u8, u32> = HashMap::new();
        for (k, para) in body.paragraphs.iter().enumerate() {
            let indent = 18. * f32::from(para.level.min(8))
                + para.style.margin_left.unwrap_or(0).max(0) as f32 / 12700.;
            let attrs = |style: &bitefoundry_pptx::TextStyle| {
                let size = style
                    .size_100pt
                    .or(para.style.size_100pt)
                    .map_or(12., |s| (s as f32 / 100.).clamp(1., 200.));
                let [r, g, b, a] = match style.fill.as_ref().or(para.style.fill.as_ref()) {
                    Some(FillSpec::Solid(spec)) => inherit
                        .theme
                        .resolve(spec, &inherit.color_map, None)
                        .map_or(INK, |c| [c.r, c.g, c.b, c.a]),
                    _ => INK,
                };
                let bold = style.bold.or(para.style.bold).unwrap_or(false);
                let italic = style.italic.or(para.style.italic).unwrap_or(false);
                Attrs::new()
                    .metrics(Metrics::new(size, size * 1.2))
                    .color(cosmic_text::Color::rgba(r, g, b, a))
                    .weight(if bold { Weight::BOLD } else { Weight::NORMAL })
                    .style(if italic { Style::Italic } else { Style::Normal })
            };
            let bullet = match &para.style.bullet {
                Some(BulletSpec::Char(c)) => Some(format!("{c} ")),
                Some(BulletSpec::AutoNum { scheme, start_at }) => {
                    let n = numbers
                        .entry(para.level)
                        .or_insert(start_at.saturating_sub(1));
                    *n += 1;
                    let lang = para.style.lang.as_deref();
                    Some(format!(
                        "{} ",
                        render::text_layout::autonum(scheme, *n, lang)
                    ))
                }
                _ => None,
            };
            if !matches!(para.style.bullet, Some(BulletSpec::AutoNum { .. })) {
                numbers.remove(&para.level);
            }
            let first = para.runs.first().map_or(&para.style, |r| &r.style);
            let spans: Vec<_> = bullet
                .map(|b| (b, attrs(first)))
                .into_iter()
                .chain(para.runs.iter().map(|run| {
                    let text = if run.line_break { "\n" } else { &run.text };
                    (text.to_owned(), attrs(&run.style))
                }))
                .collect();
            let mut buffer = Buffer::new_empty(Metrics::new(12., 14.4));
            buffer.set_size(Some((width - indent).max(36.)), None);
            buffer.set_rich_text(
                spans
                    .iter()
                    .map(|(text, attrs)| (text.as_str(), attrs.clone())),
                &attrs(&para.style),
                Shaping::Advanced,
                None,
            );
            buffer.shape_until_scroll(&mut self.system, false);
            let mut height: f32 = 0.;
            for run in buffer.layout_runs() {
                let lang = para.style.lang.as_deref();
                (self.missing).add((run.text, 0), run.glyphs, Family::SansSerif, lang);
                lines.push(NoteLine {
                    para: k,
                    x: indent,
                    top: y + run.line_top,
                    bottom: y + run.line_top + run.line_height,
                    baseline: y + run.line_y,
                    text: run.text.to_owned(),
                    glyphs: run.glyphs.to_vec(),
                });
                height = height.max(run.line_top + run.line_height);
            }
            y += height.max(14.4) + 4.;
        }
        lines
    }

    /// One page of laid-out notes, a P element per paragraph, `offset` points scrolled.
    fn draw_notes(
        &mut self,
        surface: &mut Surface<'_>,
        lines: &[NoteLine],
        [x, y]: [f32; 2],
        offset: f32,
        nodes: &mut Vec<Node>,
    ) -> Result<()> {
        surface.set_stroke(None);
        for para in lines.chunk_by(|a, b| a.para == b.para) {
            let id = surface.start_tagged(ContentTag::Span(SpanTag::empty()));
            let result = para.iter().try_for_each(|line| {
                line.glyphs
                    .chunk_by(|a, b| {
                        (a.font_id, a.font_weight, a.color_opt)
                            == (b.font_id, b.font_weight, b.color_opt)
                            && a.font_size == b.font_size
                    })
                    .try_for_each(|group| {
                        let ink = group[0]
                            .color_opt
                            .map_or([35, 42, 56, 255], |c| [c.r(), c.g(), c.b(), c.a()]);
                        let start = group.iter().map(|g| g.start).min().unwrap();
                        let end = group.iter().map(|g| g.end).max().unwrap();
                        surface.set_fill(Some(solid(ink)));
                        let origin = [x + line.x, y + line.baseline - offset];
                        self.glyphs(surface, origin, group, &line.text[start..end])
                    })
            });
            surface.end_tagged();
            nodes.push(TagGroup::with_children(tagging::Tag::P, vec![id.into()]).into());
            result?;
        }
        Ok(())
    }

    /// The font database for SVG text, refreshed when deck fonts are added. It
    /// leaves out restricted faces, since SVG text is always embedded.
    fn svg_db(&mut self) -> Arc<fontdb::Database> {
        let count = self.system.db().len();
        if let Some((n, db)) = &self.svg_db {
            if *n == count {
                return db.clone();
            }
        }
        let mut db = self.system.db().clone();
        let memo = &mut self.embeddable;
        let restricted: Vec<_> = db
            .faces()
            .filter(|f| !embeddable(memo, &db, f.id))
            .map(|f| f.id)
            .collect();
        for id in restricted {
            db.remove_face(id);
        }
        let db = Arc::new(db);
        self.svg_db = Some((count, db.clone()));
        db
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

/// One laid-out line of speaker notes, in points from the top of the notes.
struct NoteLine {
    para: usize,
    x: f32,
    top: f32,
    bottom: f32,
    baseline: f32,
    /// The whole paragraph line that glyph offsets index.
    text: String,
    glyphs: Vec<LayoutGlyph>,
}

/// Split notes into pages of `first`, then `rest`, points: the line range of each
/// page and the offset of its top. There is always at least one page.
fn paginate(lines: &[NoteLine], first: f32, rest: f32) -> Vec<(Range<usize>, f32)> {
    let mut pages = Vec::new();
    let (mut start, mut offset, mut room) = (0, 0., first);
    for (i, line) in lines.iter().enumerate() {
        if i > start && line.bottom - offset > room {
            pages.push((start..i, offset));
            (start, offset, room) = (i, line.top, rest);
        }
    }
    pages.push((start..lines.len(), offset));
    pages
}

/// Components of a JPEG's first frame: 4 for CMYK and YCCK.
pub(super) fn jpeg_components(bytes: &[u8]) -> Option<u8> {
    let mut i = 2;
    while i + 4 <= bytes.len() && bytes[i] == 0xff {
        let marker = bytes[i + 1];
        if marker == 0xff {
            i += 1;
            continue;
        }
        if matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            return bytes.get(i + 9).copied();
        }
        i += 2 + usize::from(u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]));
    }
    None
}

fn image(deck: &PptxDeck, part: &str, effects: &ImageEffects) -> Option<Image> {
    if part.is_empty() {
        return None;
    }
    let bytes = deck.package().read_part(part).ok()?;
    // Krilla defers decoding until document finish. Validate the full stream
    // with the raster decoder's header and allocation limits first.
    let mut pix = render::decode(&bytes)?;
    let png = |pix: &tiny_skia::Pixmap| Image::from_png(pix.encode_png().ok()?.into(), true).ok();
    if effects.recolors() {
        effects.recolor(&mut pix);
        return png(&pix);
    }
    // CMYK and YCCK JPEGs pass through as the decoded RGB pixels: viewers
    // disagree on whether their channels are inverted.
    if bytes.starts_with(&[0xff, 0xd8]) && jpeg_components(&bytes) != Some(4) {
        if let Ok(image) = Image::from_jpeg(bytes.into(), true) {
            return Some(image);
        }
    }
    png(&pix)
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

/// The bitmaps a filtered group paints at 144 DPI, the reflection first, with
/// their rectangles in points. `media` and `swash` last one export.
pub(super) fn filtered_layers(
    op: &SceneOp,
    deck: &PptxDeck,
    fonts: &mut FontSystem,
    media: &mut MediaCache,
    swash: &mut SwashCache,
) -> Vec<(tiny_skia::Pixmap, [f32; 4])> {
    let SceneOp::FilteredGroup {
        rect_pt,
        outline,
        soft_edge_pt,
        reflection,
        ops,
    } = op
    else {
        return Vec::new();
    };
    // Fonts are only added during an export, so the face count tells their generation.
    media.sync_fonts(fonts.db().len() as u64, || Arc::new(fonts.db().clone()));
    // The top bit keeps package revisions apart from studio media keys.
    let key = deck.package().revision() | (1u64 << 63);
    let group = media.filtered(key, op, 2., |media| {
        render::raster::rasterize_filtered_group(
            *rect_pt,
            outline,
            *soft_edge_pt,
            reflection.as_ref(),
            ops,
            2.,
            deck,
            key,
            media,
            fonts,
            swash,
        )
    });
    let Some((layer, s, reflected)) = group.as_deref() else {
        return Vec::new();
    };
    let at = |pix: &tiny_skia::Pixmap, [x, y]: [f32; 2]| {
        let r = [x, y, pix.width() as f32 / s, pix.height() as f32 / s];
        (pix.clone(), r)
    };
    let mut out: Vec<_> = reflected.iter().map(|(p, r)| at(p, [r[0], r[1]])).collect();
    out.push(at(layer, [rect_pt[0], rect_pt[1]]));
    out
}

fn draw(
    surface: &mut Surface<'_>,
    op: &SceneOp,
    deck: &PptxDeck,
    fonts: &mut PdfFonts,
    images: &mut HashMap<String, Option<Image>>,
    pushed: &mut Vec<bool>,
) -> Result<()> {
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
        SceneOp::FilteredGroup { .. } => {
            let (system, media, swash) = (&mut fonts.system, &mut fonts.media, &mut fonts.swash);
            for (pix, r) in filtered_layers(op, deck, system, media, swash) {
                if let Some(img) = pix
                    .encode_png()
                    .ok()
                    .and_then(|png| Image::from_png(png.into(), true).ok())
                {
                    draw_image(surface, Some(img), r, None, 1.);
                }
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
            let db = fonts.svg_db();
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
                // The leftmost glyph, which is the last one in right-to-left runs.
                let left = run.glyphs.iter().map(|g| g.x).fold(f32::INFINITY, f32::min);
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
}

/// What a display list op is in the tag tree.
enum Role {
    Heading(String),
    Text,
    Figure(Option<String>),
}

fn alt(shape: &ShapeNode) -> Option<String> {
    [&shape.alt_desc, &shape.alt_title]
        .into_iter()
        .flatten()
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .map(str::to_owned)
}

fn picture_alts(shape: &ShapeNode, out: &mut Vec<Option<String>>) {
    match &shape.kind {
        ShapeKind::Group { children, .. } => {
            children.iter().for_each(|c| picture_alts(c, out));
        }
        ShapeKind::Picture { .. } => out.push(alt(shape)),
        _ => {}
    }
}

/// The alt text of each image, SVG and filtered layer a slide shape paints, by
/// op index. Pictures in a group take their own text in paint order, else the group's.
pub(super) fn figure_alts(
    scene: &SlideScene,
    shapes: &[ShapeNode],
) -> HashMap<usize, Option<String>> {
    let mut out = HashMap::new();
    for shape in shapes {
        let Some(range) = scene.shape_op_ranges.get(&shape.id) else {
            continue;
        };
        let mut pictures = Vec::new();
        picture_alts(shape, &mut pictures);
        let own = alt(shape);
        let figures = range.clone().filter(|&i| {
            matches!(
                scene.ops.get(i),
                Some(
                    SceneOp::DrawImage { .. }
                        | SceneOp::DrawSvg { .. }
                        | SceneOp::FilteredGroup { .. }
                )
            )
        });
        for (k, i) in figures.enumerate() {
            let text = pictures.get(k).cloned().flatten().or_else(|| own.clone());
            out.insert(i, text);
        }
    }
    out
}

fn roles(scene: &SlideScene, shapes: &[ShapeNode], title: &str) -> HashMap<usize, Role> {
    let titles: HashSet<u32> = shapes
        .iter()
        .filter(|s| {
            s.placeholder
                .as_ref()
                .is_some_and(|p| matches!(p.kind.as_str(), "title" | "ctrTitle"))
        })
        .map(|s| s.id)
        .collect();
    let mut roles: HashMap<_, _> = figure_alts(scene, shapes)
        .into_iter()
        .map(|(i, alt)| (i, Role::Figure(alt)))
        .collect();
    for (i, op) in scene.ops.iter().enumerate() {
        if let SceneOp::DrawText { shape_id, .. } = op {
            let role = if titles.contains(shape_id) {
                Role::Heading(title.to_owned())
            } else {
                Role::Text
            };
            roles.insert(i, role);
        }
    }
    roles
}

/// Paint the scene, wrapping text and figures in marked content for `nodes`.
fn replay(
    surface: &mut Surface<'_>,
    scene: &SlideScene,
    deck: &PptxDeck,
    fonts: &mut PdfFonts,
    images: &mut HashMap<String, Option<Image>>,
    roles: &HashMap<usize, Role>,
    nodes: &mut Vec<Node>,
) -> Result<()> {
    // Surface requires balanced pushes, even when a resource fails to load.
    let mut pushed = Vec::new();
    let result = scene.ops.iter().enumerate().try_for_each(|(i, op)| {
        let Some(role) = roles.get(&i) else {
            return draw(surface, op, deck, fonts, images, &mut pushed);
        };
        let id = surface.start_tagged(match role {
            Role::Figure(_) => ContentTag::Other,
            _ => ContentTag::Span(SpanTag::empty()),
        });
        let result = draw(surface, op, deck, fonts, images, &mut pushed);
        surface.end_tagged();
        let tag: tagging::TagKind = match role {
            Role::Heading(title) => tagging::Tag::Hn(NonZeroU16::MIN, Some(title.clone())).into(),
            Role::Text => tagging::Tag::P.into(),
            Role::Figure(alt) => tagging::Tag::Figure(alt.clone()).into(),
        };
        nodes.push(TagGroup::with_children(tag, vec![id.into()]).into());
        result
    });
    for _ in pushed.into_iter().filter(|v| *v) {
        surface.pop();
    }
    result
}

/// Paint page furniture as a layout artifact, outside the tag tree.
fn artifact<R>(surface: &mut Surface<'_>, paint: impl FnOnce(&mut Surface<'_>) -> R) -> R {
    surface.start_tagged(ContentTag::Artifact(Artifact::with_kind(
        ArtifactType::Layout,
    )));
    let result = paint(surface);
    surface.end_tagged();
    result
}

pub(super) fn slide_title(slide: &SlideInfo) -> String {
    slide
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| format!("Slide {}", slide.index + 1), str::to_owned)
}

/// The exported slide a `ppaction://hlinkshowjump` link on slide `pos` of `len` goes to.
pub(super) fn show_jump(action: &str, pos: usize, len: usize) -> Option<usize> {
    let action = action.to_ascii_lowercase();
    let query = action.strip_prefix("ppaction://hlinkshowjump?")?;
    match query.split('&').find_map(|kv| kv.strip_prefix("jump="))? {
        "nextslide" => Some(pos + 1).filter(|&n| n < len),
        "previousslide" => pos.checked_sub(1),
        "firstslide" => Some(0),
        "lastslide" | "endshow" => len.checked_sub(1),
        _ => None,
    }
}

/// Paper in points for every layout but `Deck`.
fn paper(options: &ExportOptions) -> [f32; 2] {
    let [w, h] = match options.paper_size {
        PaperSize::Letter => [612., 792.],
        PaperSize::A4 => [595.28, 841.89],
    };
    if options.landscape {
        [h, w]
    } else {
        [w, h]
    }
}

/// Columns and rows of slides on a page.
fn grid(layout: PdfLayout) -> (usize, usize) {
    match layout {
        PdfLayout::Handout4 => (2, 2),
        PdfLayout::Handout6 => (2, 3),
        PdfLayout::Handout3 => (1, 3),
        _ => (1, 2),
    }
}

/// Where a `slide` sized slide goes in `slot` of a `page` sized page, inside 24 pt margins.
fn tile(layout: PdfLayout, slot: usize, [w, h]: [f32; 2], [pw, ph]: [f32; 2]) -> Transform {
    if layout == PdfLayout::Deck {
        return Transform::identity();
    }
    let (cols, rows) = grid(layout);
    let (cw, ch) = ((pw - 48.) / cols as f32, (ph - 48.) / rows as f32);
    // Handout3 keeps the right of each row for note lines.
    let fit = if layout == PdfLayout::Handout3 {
        cw * 0.46
    } else {
        cw
    };
    let scale = ((fit - 16.) / w).min((ch - 28.) / h);
    let x = 24. + (slot % cols) as f32 * cw + (fit - w * scale) / 2.;
    let y = 24. + (slot / cols) as f32 * ch + (ch - 16. - h * scale) / 2.;
    Transform::from_row(scale, 0., 0., scale, x, y)
}

/// Six ruled lines for notes beside the slide in row `slot` of a `Handout3` page.
fn note_rules(surface: &mut Surface<'_>, slot: usize, [pw, ph]: [f32; 2]) {
    let ch = (ph - 48.) / 3.;
    let (left, right) = (24. + (pw - 48.) * 0.52, pw - 24.);
    let mut rules = PathBuilder::new();
    for k in 1..=6 {
        let y = 24. + slot as f32 * ch + ch * k as f32 / 7.;
        rules.move_to(left, y);
        rules.line_to(right, y);
    }
    if let Some(p) = rules.finish() {
        surface.set_fill(None);
        surface.set_stroke(Some(Stroke {
            paint: rgb::Color::new(180, 186, 196).into(),
            width: 0.5,
            ..Default::default()
        }));
        surface.draw_path(&p);
    }
}

/// A W3CDTF timestamp, `YYYY[-MM[-DD[Thh:mm[:ss[.s]][Z|+hh:mm|-hh:mm]]]]`.
fn w3c_date(s: &str) -> Option<DateTime> {
    let s = s.trim();
    let num = |r: Range<usize>| s.get(r)?.parse::<u8>().ok();
    let mut date = DateTime::new(s.get(..4)?.parse().ok()?);
    if s.len() >= 7 {
        date = date.month(num(5..7)?);
    }
    if s.len() >= 10 {
        date = date.day(num(8..10)?);
    }
    if s.len() >= 16 {
        date = date.hour(num(11..13)?).minute(num(14..16)?);
        let mut zone = s.get(16..)?;
        if let Some(rest) = zone.strip_prefix(':') {
            date = date.second(rest.get(..2)?.parse().ok()?);
            zone = rest
                .get(2..)?
                .trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
        }
        date = match zone.strip_prefix(['+', '-']) {
            Some(offset) => {
                let hours: i8 = offset.get(..2)?.parse().ok()?;
                let sign = if zone.starts_with('-') { -1 } else { 1 };
                date.utc_offset_hour(sign * hours)
                    .utc_offset_minute(offset.get(3..5)?.parse().ok()?)
            }
            None => date.utc_offset_hour(0),
        };
    }
    Some(date)
}

/// Document properties from `docProps/core.xml`, with this program as creator and producer.
fn metadata(deck: &PptxDeck) -> Metadata {
    let tool = format!("pptx v{}", env!("CARGO_PKG_VERSION"));
    let meta = Metadata::new().creator(tool.clone()).producer(tool);
    let Some(core) = deck.core_properties().ok().flatten() else {
        return meta;
    };
    let text = |v: Option<String>| v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let mut meta = meta;
    if let Some(title) = text(core.title) {
        meta = meta.title(title);
    }
    if let Some(author) = text(core.creator) {
        meta = meta.authors(vec![author]);
    }
    if let Some(about) = text(core.subject).or(text(core.description)) {
        meta = meta.description(about);
    }
    if let Some(words) = text(core.keywords) {
        let words = words
            .split([',', ';'])
            .map(str::trim)
            .filter(|w| !w.is_empty());
        meta = meta.keywords(words.map(str::to_owned).collect());
    }
    if let Some(date) = text(core.created)
        .or(text(core.modified))
        .and_then(|d| w3c_date(&d))
    {
        meta = meta.creation_date(date);
    }
    meta
}

/// Runs of consecutive exported slides, with the deck section they share.
fn section_runs<'a>(
    deck: &'a PptxDeck,
    slides: &[&SlideInfo],
) -> Vec<(Option<&'a SectionInfo>, Range<usize>)> {
    let mut runs: Vec<(Option<&SectionInfo>, Range<usize>)> = Vec::new();
    for (i, slide) in slides.iter().enumerate() {
        let section = deck
            .sections()
            .iter()
            .find(|s| s.slide_ids.contains(&slide.slide_id));
        match runs.last_mut() {
            Some((Some(last), range)) if section.is_some_and(|s| s.id == last.id) => {
                range.end = i + 1;
            }
            _ => runs.push((section, i..i + 1)),
        }
    }
    runs
}

/// The PDF, its page count, and the fonts with what they replaced or lacked. Tests inspect
/// uncompressed streams.
fn render_pdf(
    deck: &PptxDeck,
    options: &ExportOptions,
    compress: bool,
) -> Result<(Vec<u8>, usize, PdfFonts)> {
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
    let slide_size = [size.cx_emu as f32 / 12700., size.cy_emu as f32 / 12700.];
    let [w, h] = slide_size;
    if Size::from_wh(w, h).is_none() {
        return Err(bad("Invalid slide dimensions"));
    }
    let page_size = if layout == PdfLayout::Deck {
        slide_size
    } else {
        paper(options)
    };
    let [pw, ph] = page_size;
    let settings = || PageSettings::from_wh(pw, ph).ok_or_else(|| bad("Invalid page size"));
    let mut fonts = PdfFonts::new(font_system())?;
    let mut images = HashMap::new();
    // Notes are laid out first, so that links know the pages that long notes add.
    let notes_box = [32., ph / 2. + 8., pw - 64., ph / 2. - 40.];
    let mut notes = Vec::new();
    if layout == PdfLayout::Notes {
        for slide in &slides {
            let lines = match deck.notes(slide.slide_id)? {
                Some(n) => {
                    let inherit = deck.slide_resolved(slide.slide_id)?.slide;
                    fonts.note_lines(&n.body, &inherit, notes_box[2])
                }
                None => Vec::new(),
            };
            let pages = paginate(&lines, notes_box[3], ph - 76.);
            notes.push((lines, pages));
        }
    }
    // The page each slide starts on, and the page count, from the pages actually emitted.
    let (first_page, pages): (Vec<usize>, usize) = if layout == PdfLayout::Notes {
        let mut pages = 0;
        let starts = notes
            .iter()
            .map(|(_, slide_pages)| {
                let start = pages;
                pages += slide_pages.len();
                start
            })
            .collect();
        (starts, pages)
    } else {
        let starts = (0..slides.len()).map(|i| i / per_page).collect();
        (starts, slides.len().div_ceil(per_page))
    };
    let dests: Vec<_> = (0..slides.len())
        .map(|i| {
            let t = tile(layout, i % per_page, slide_size, page_size);
            XyzDestination::new(first_page[i], Point::from_xy(t.tx(), t.ty()))
        })
        .collect();
    let index: HashMap<_, _> = slides
        .iter()
        .enumerate()
        .map(|(i, s)| (s.slide_id, i))
        .collect();
    let runs = section_runs(deck, &slides);
    let mut outline = Outline::new();
    for (section, range) in &runs {
        let nodes = range
            .clone()
            .map(|i| OutlineNode::new(slide_title(slides[i]), dests[i].clone()));
        match section {
            Some(s) => {
                let name = Some(s.name.trim()).filter(|n| !n.is_empty());
                let name = name.unwrap_or("Untitled Section").to_owned();
                let mut node = OutlineNode::new(name, dests[range.start].clone());
                nodes.for_each(|n| node.push_child(n));
                outline.push_child(node);
            }
            None => nodes.for_each(|n| outline.push_child(n)),
        }
    }
    // PDF 2.0 keeps document properties in XMP alone, since its info dictionary is deprecated;
    // PDF 1.7 would also repeat them there and role-map `/Title` in the structure tree.
    let configuration = ConfigurationBuilder::new()
        .with_version(PdfVersion::Pdf20)
        .finish()
        .map_err(|e| bad(format!("{e:?}")))?;
    let mut doc = Document::new_with(SerializeSettings {
        configuration,
        compress_content_streams: compress,
        ..Default::default()
    });
    doc.set_metadata(metadata(deck));
    doc.set_outline(outline);
    let mut groups: Vec<Vec<Node>> = Vec::with_capacity(slides.len());
    for (c, chunk) in slides.chunks(per_page).enumerate() {
        let mut page = doc.start_page_with(settings()?);
        let mut surface = page.surface();
        let mut links = Vec::new();
        for (slot, slide) in chunk.iter().enumerate() {
            let i = c * per_page + slot;
            let id = slide.slide_id;
            let inherit = deck.slide_resolved(id)?.slide;
            let shapes = deck.shapes(id)?;
            let scene = SlideScene::from_parts(deck, id, &mut fonts.system, &inherit, &shapes)?;
            fonts.missing.merge(&scene.missing_glyphs);
            fonts.learn_deck_faces();
            fonts.record_families(&inherit, &shapes);
            let roles = roles(&scene, &shapes, &slide_title(slide));
            let mut nodes = Vec::new();
            let tx = tile(layout, slot, slide_size, page_size);
            let frame = rect([0., 0., w, h]).ok_or_else(|| bad("Invalid slide dimensions"))?;
            surface.push_transform(&tx);
            surface.push_clip_path(&frame, &FillRule::NonZero);
            let result = replay(
                &mut surface,
                &scene,
                deck,
                &mut fonts,
                &mut images,
                &roles,
                &mut nodes,
            );
            surface.pop();
            if layout != PdfLayout::Deck {
                artifact(&mut surface, |s| {
                    s.set_fill(None);
                    s.set_stroke(Some(Stroke {
                        paint: rgb::Color::new(146, 155, 169).into(),
                        width: 0.7 / tx.sx(),
                        ..Default::default()
                    }));
                    s.draw_path(&frame);
                });
            }
            surface.pop();
            result?;
            match layout {
                PdfLayout::Deck => {}
                PdfLayout::Notes => {
                    let (lines, pages) = &notes[i];
                    let (range, offset) = &pages[0];
                    let origin = [notes_box[0], notes_box[1]];
                    let lines = &lines[range.clone()];
                    fonts.draw_notes(&mut surface, lines, origin, *offset, &mut nodes)?;
                }
                _ => {
                    if layout == PdfLayout::Handout3 {
                        artifact(&mut surface, |s| note_rules(s, slot, page_size));
                    }
                    let number = (slide.index + 1).to_string();
                    let at = [tx.tx(), tx.ty() + h * tx.sy() + 3., 100., 16.];
                    artifact(&mut surface, |s| fonts.label(s, &number, at, 10.))?;
                }
            }
            for link in scene.links {
                let dest = |k: usize| Target::Destination(Destination::Xyz(dests[k].clone()));
                let target = match link.target {
                    HyperlinkAction::External(url) => {
                        Target::Action(Action::Link(LinkAction::new(url)))
                    }
                    HyperlinkAction::SlideJump {
                        target_slide_id, ..
                    } => match index.get(&target_slide_id) {
                        Some(&k) => dest(k),
                        None => continue,
                    },
                    HyperlinkAction::Builtin(action) => match show_jump(&action, i, slides.len()) {
                        Some(k) => dest(k),
                        None => continue,
                    },
                };
                let [x, y, w, h] = link.rect_pt;
                if let Some(bounds) = Rect::from_xywh(x, y, w, h)
                    .and_then(|r| r.transform(transform(link.transform)))
                    .and_then(|r| r.transform(tx))
                {
                    links.push(LinkAnnotation::new(bounds, target));
                }
            }
            groups.push(nodes);
        }
        drop(surface);
        for link in links {
            page.add_annotation(link.into());
        }
        page.finish();
        // Notes too long for the notes page continue on pages of their own.
        if layout == PdfLayout::Notes {
            let (lines, pages) = &notes[c];
            for (range, offset) in &pages[1..] {
                let mut page = doc.start_page_with(settings()?);
                let mut surface = page.surface();
                let nodes = groups.last_mut().expect("slide group");
                let lines = &lines[range.clone()];
                fonts.draw_notes(&mut surface, lines, [32., 40.], *offset, nodes)?;
            }
        }
    }
    let mut groups = groups
        .into_iter()
        .map(|nodes| Node::from(TagGroup::with_children(tagging::Tag::Section, nodes)));
    let mut tree = TagTree::new();
    for (section, range) in &runs {
        let slides: Vec<_> = groups.by_ref().take(range.len()).collect();
        if section.is_some() {
            tree.push(TagGroup::with_children(tagging::Tag::Part, slides));
        } else {
            slides.into_iter().for_each(|s| tree.push(s));
        }
    }
    doc.set_tag_tree(tree);
    let bytes = doc.finish().map_err(bad)?;
    Ok((bytes, pages, fonts))
}

pub fn export_pdf(
    deck: &PptxDeck,
    output: &Path,
    options: &ExportOptions,
) -> Result<PdfExportResult> {
    check_target(output, options.overwrite)?;
    let (bytes, pages, fonts) = render_pdf(deck, options, true)?;
    write_atomic(output, &bytes, options.overwrite)?;
    Ok(PdfExportResult {
        output_path: output.into(),
        pages,
        bytes: bytes.len(),
        layout: options.layout,
        substituted_fonts: fonts.substituted.into_iter().collect(),
        warnings: fonts.missing.warnings(),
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
    missing: MissingGlyphs,
}

impl<'a> Raster<'a> {
    fn new(deck: &'a PptxDeck) -> Self {
        Self {
            deck,
            media: MediaCache::new(),
            fonts: font_system(),
            swash: SwashCache::new(),
            missing: MissingGlyphs::default(),
        }
    }

    fn scene(&mut self, id: u32) -> Result<SlideScene> {
        let scene = SlideScene::build(self.deck, id, &mut self.fonts)?;
        self.missing.merge(&scene.missing_glyphs);
        Ok(scene)
    }

    /// Rows `y..y + rows` of the slide at `width` by `height` pixels, as straight RGBA.
    fn band(
        &mut self,
        scene: &SlideScene,
        [width, height]: [u32; 2],
        y: u32,
        rows: u32,
    ) -> Result<Vec<u8>> {
        let mut pix = tiny_skia::Pixmap::new(width, rows)
            .ok_or_else(|| bad("Invalid PNG band dimensions"))?;
        render::render_scene_to_surface(
            scene,
            self.deck,
            0,
            &mut self.media,
            &mut self.fonts,
            &mut self.swash,
            &mut PixelSurface::new(pix.data_mut(), width, rows),
            [0., -(y as f32), width as f32, height as f32],
        );
        Ok(pix.take_demultiplied())
    }

    fn encode(
        &mut self,
        out: impl Write,
        id: u32,
        width: u32,
        height: u32,
        rows: u32,
    ) -> Result<()> {
        let scene = self.scene(id)?;
        let mut encoder = png::Encoder::new(out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().map_err(bad)?;
        let mut stream = writer.stream_writer().map_err(bad)?;
        for y in (0..height).step_by(rows as usize) {
            let h = rows.min(height - y);
            stream.write_all(&self.band(&scene, [width, height], y, h)?)?;
        }
        stream.finish().map_err(bad)?;
        writer.finish().map_err(bad)
    }

    /// The slides as one PNG, painted in bands of pixel rows, labelled with their deck numbers.
    fn sheet(
        &mut self,
        slides: &[&SlideInfo],
        size: [u32; 2],
        grid: GridCols,
    ) -> Result<(Vec<u8>, ContactSheetLayout)> {
        let scenes = (slides.iter().map(|s| self.scene(s.slide_id))).collect::<Result<Vec<_>>>()?;
        let labels: Vec<_> = slides.iter().map(|s| (s.index + 1).to_string()).collect();
        let options = ContactSheetOptions::default();
        let layout =
            ContactSheetLayout::new(slides.len(), size[0], size[1], grid, &options).map_err(bad)?;
        let budget = DEFAULT_BAND_BUDGET_BYTES;
        let png = encode_contact_sheet_streaming(&layout, &labels, budget, |i, y, rows, rgba| {
            rgba.copy_from_slice(&self.band(&scenes[i], size, y, rows)?);
            Ok(())
        })
        .map_err(|e| bad(format!("{e:#}")))?;
        Ok((png, layout))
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

/// Stage a file for each path with `write`, then publish them together, restoring the
/// originals if any fails. The paths share a directory, made when `create_dir` allows.
pub(super) fn write_batch(
    files: &[PathBuf],
    overwrite: bool,
    create_dir: bool,
    mut write: impl FnMut(usize, &mut NamedTempFile) -> Result<()>,
) -> Result<()> {
    // Numbered paths are unique by construction. Existing hard links may alias.
    let mut identities = HashSet::new();
    let mut existing = Vec::new();
    for path in files {
        let exists = check_target(path, overwrite)?;
        if exists && !identities.insert(same_file::Handle::from_path(path)?) {
            return Err(bad("Duplicate output destination"));
        }
        existing.push(exists);
    }
    drop(identities);
    let dir = parent(&files[0]);
    let create_dir = create_dir && !dir.try_exists()?;
    if create_dir {
        fs::create_dir_all(dir)?;
    }
    let stage = || {
        let mut staged = Vec::new();
        for i in 0..files.len() {
            let mut tmp = NamedTempFile::new_in(dir)?;
            write(i, &mut tmp)?;
            staged.push(tmp);
        }
        let backups = files
            .iter()
            .zip(existing)
            .map(|(path, exists)| exists.then(|| backup(path)).transpose())
            .collect::<Result<_>>()?;
        publish_batch(files, staged, backups)
    };
    let result = stage();
    if result.is_err() && create_dir {
        let _ = fs::remove_dir(dir);
    }
    result
}

/// The selected slides and their size in pixels at `options.dpi`.
fn png_slides<'a>(
    deck: &'a PptxDeck,
    options: &ExportOptions,
) -> Result<(Vec<&'a SlideInfo>, [u32; 2])> {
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
    Ok((slides, [width_px, height_px]))
}

/// Slides drawn in memory: a PNG each, or one contact sheet with `grid`.
pub(crate) struct RenderedPngs {
    pub images: Vec<Vec<u8>>,
    pub width_px: u32,
    pub height_px: u32,
    pub grid: Option<SheetGrid>,
    pub warnings: Vec<RenderWarning>,
}

pub(crate) fn render_pngs(
    deck: &PptxDeck,
    options: &ExportOptions,
    grid: Option<GridCols>,
) -> Result<RenderedPngs> {
    let (slides, size) = png_slides(deck, options)?;
    let mut raster = Raster::new(deck);
    let ([width_px, height_px], mut images) = (size, Vec::new());
    if let Some(grid) = grid {
        let (png, layout) = raster.sheet(&slides, size, grid)?;
        return Ok(RenderedPngs {
            images: vec![png],
            width_px: layout.sheet_w,
            height_px: layout.sheet_h,
            grid: Some(SheetGrid {
                cols: layout.cols,
                rows: layout.rows,
            }),
            warnings: raster.missing.warnings(),
        });
    }
    let rows = band_rows(width_px, height_px)?;
    for slide in slides {
        let mut png = Vec::new();
        raster.encode(&mut png, slide.slide_id, width_px, height_px, rows)?;
        images.push(png);
    }
    Ok(RenderedPngs {
        images,
        width_px,
        height_px,
        grid: None,
        warnings: raster.missing.warnings(),
    })
}

/// The selected slides as one contact sheet in the file `output`, and its PNG bytes.
pub(crate) fn export_contact_sheet(
    deck: &PptxDeck,
    output: &Path,
    options: &ExportOptions,
    grid: GridCols,
) -> Result<(PngExportResult, Vec<u8>)> {
    check_target(output, options.overwrite)?;
    let mut sheet = render_pngs(deck, options, Some(grid))?;
    let png = sheet.images.remove(0);
    write_atomic(output, &png, options.overwrite)?;
    let result = PngExportResult {
        files: vec![output.into()],
        dpi: options.dpi,
        width_px: sheet.width_px,
        height_px: sheet.height_px,
        grid: sheet.grid,
        warnings: sheet.warnings,
    };
    Ok((result, png))
}

pub fn export_pngs(
    deck: &PptxDeck,
    output_dir: &Path,
    options: &ExportOptions,
) -> Result<PngExportResult> {
    export_pngs_with(deck, output_dir, options, None)
}

/// [`export_pngs`], also keeping each file's bytes in `images`.
pub(crate) fn export_pngs_with(
    deck: &PptxDeck,
    output_dir: &Path,
    options: &ExportOptions,
    mut images: Option<&mut Vec<Vec<u8>>>,
) -> Result<PngExportResult> {
    let (slides, [width_px, height_px]) = png_slides(deck, options)?;
    let rows = band_rows(width_px, height_px)?;
    let single = slides.len() == 1
        && output_dir
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("png"));
    // Directory exports keep each slide's deck number, also when hidden slides are skipped.
    let files: Vec<_> = slides
        .iter()
        .map(|slide| {
            if single {
                output_dir.to_owned()
            } else {
                output_dir.join(format!("slide-{:03}.png", slide.index + 1))
            }
        })
        .collect();
    let mut raster = Raster::new(deck);
    write_batch(&files, options.overwrite, !single, |i, tmp| {
        let id = slides[i].slide_id;
        let Some(images) = images.as_deref_mut() else {
            return raster.encode(tmp, id, width_px, height_px, rows);
        };
        let mut png = Vec::new();
        raster.encode(&mut png, id, width_px, height_px, rows)?;
        tmp.write_all(&png)?;
        images.push(png);
        Ok(())
    })?;
    Ok(PngExportResult {
        files,
        dpi: options.dpi,
        width_px,
        height_px,
        grid: None,
        warnings: raster.missing.warnings(),
    })
}

/// Keep the file available for asynchronous print handlers after the CLI exits.
pub fn print_deck_pdf(deck: &PptxDeck, options: &ExportOptions) -> Result<PdfExportResult> {
    let dir = std::env::temp_dir().join("pptx-cli-print");
    let pdf = spool_pdf(deck, options, &dir)?;
    desktop::print_pdf(&pdf.output_path).map_err(bad)?;
    Ok(pdf)
}

fn spool_pdf(deck: &PptxDeck, options: &ExportOptions, dir: &Path) -> Result<PdfExportResult> {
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
    let mut result = export_pdf(
        deck,
        &path,
        &ExportOptions {
            overwrite: true,
            ..options.clone()
        },
    )?;
    result.output_path = path.keep().map_err(|e| e.error)?;
    Ok(result)
}

#[test]
fn spool_survives_return_and_expires_only_old_print_jobs() -> anyhow::Result<()> {
    use std::time::{Duration, SystemTime};
    let dir = tempfile::tempdir()?;
    let deck = PptxDeck::blank()?;
    let spool = || spool_pdf(&deck, &Default::default(), dir.path()).map(|pdf| pdf.output_path);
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

#[test]
fn three_slide_handouts_rule_note_lines_beside_each_slide() -> anyhow::Result<()> {
    let deck = PptxDeck::open("tests/fixtures/deck_kr.pptx")?;
    let options = ExportOptions {
        layout: PdfLayout::Handout3,
        ..Default::default()
    };
    let (bytes, pages, ..) = render_pdf(&deck, &options, false)?;
    assert_eq!(pages, deck.slides().len().div_ceil(3));
    // Six light 0.5 pt rules beside each slide, in the right half of the page.
    let pdf = String::from_utf8_lossy(&bytes);
    let rules: Vec<_> = pdf
        .match_indices("0.7058824 0.7294118 0.76862746 RG 0.5 w ")
        .map(|(at, head)| {
            let ops = &pdf[at + head.len()..];
            let ops = &ops[..ops.find("\nS").unwrap()];
            let left: f32 = ops.split(' ').next().unwrap().parse().unwrap();
            (ops.matches(" m ").count(), left > 612. / 2.)
        })
        .collect();
    assert_eq!(rules, vec![(6, true); deck.slides().len()]);
    Ok(())
}
