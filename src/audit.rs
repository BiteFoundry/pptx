mod extended;

pub(crate) use extended::package_findings;
pub use extended::{ExtendedFinding, Extent, PackageFinding};

use crate::render::{
    fonts::{font_system, MissingGlyphs, RenderWarning},
    geom_paths::shape_geom,
    text_layout::{load_and_inspect_embedded_fonts, script},
    EmbeddedFontStatus, MediaCache, SlideScene,
};
use bitefoundry_pptx::{
    inherit::PlaceholderProps,
    resolve_table_background,
    shapes::{compose_group_affine, Affine2D},
    tables::{resolve_cell_style_with_theme, TableStyleSet},
    theme::{StyleMatrix, ThemeStyle},
    xml_util::{self, Element, NS_DML, NS_REL},
    ChartKind, ColorSpec, FillSpec, FontCollection, GraphicFrameKind, Inheritance, LineSpec,
    OleNode, PptxDeck, Result, RgbaColor, ShapeGeom, ShapeKind, ShapeNode, ShapeStyleRef,
    SlideInfo, SlideSize, TableData, TextBody, TextStyle, TextStyleCascade, WorkingParts,
};
use cosmic_text::FontSystem;
use extended::{image_info, Content, Drawn, ImageInfo};
use serde::Serialize;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    iter::once,
};

const CHECKS: [&str; 7] = [
    "missing_alt",
    "unreplaced_token",
    "empty_slide",
    "missing_notes",
    "shape_off_slide",
    "low_contrast",
    "text_overflow",
];
/// Rendering fidelity checks, listed apart: clients match the seven names of
/// `checks_run`.
const FIDELITY_CHECKS: [&str; 4] = [
    "unsupported_embedded_font",
    "missing_font",
    "broken_link",
    "fallback_element",
];
/// The stock Office faces [PptxDeck::blank] gives every new deck. Hosts without
/// Office lack them, so reporting them would flag every new deck.
const STOCK_FACES: [&str; 2] = ["Calibri", "Calibri Light"];
const WHITE: RgbaColor = RgbaColor {
    r: 255,
    g: 255,
    b: 255,
    a: 255,
};

#[derive(Serialize, Debug)]
pub struct Finding {
    pub slide_id: u32,
    pub slide_index: usize,
    pub shape_id: Option<u32>,
    pub check: &'static str,
    pub severity: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contrast_ratio: Option<f64>,
}

#[derive(Serialize, Debug, Default)]
pub struct Summary {
    pub slides: usize,
    pub warnings: usize,
    pub info: usize,
}

#[derive(Serialize, Debug, Default)]
pub struct AuditReport {
    pub checks_run: Vec<String>,
    pub fidelity_checks_run: Vec<String>,
    pub summary: Summary,
    pub findings: Vec<Finding>,
    /// Broken part references. The `audit` op fills this from the package, before it reads
    /// the slides.
    pub package_findings: Vec<PackageFinding>,
    /// `z_order_occlusion`, `picture_aspect_distorted` and `preset_adjust_refused`, which
    /// `summary` does not count.
    pub extended_findings: Vec<ExtendedFinding>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<RenderWarning>,
}

pub(crate) fn plain(body: &TextBody) -> String {
    body.paragraphs
        .iter()
        .map(|p| p.runs.iter().map(|r| r.text.as_str()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn luminance(c: RgbaColor) -> f64 {
    let linear = |v: u8| {
        let v = v as f64 / 255.;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
}

fn token(s: &str) -> bool {
    s.split_once("{{").is_some_and(|(_, v)| v.contains("}}"))
        || s.contains("<TODO>")
        || s.contains("TODO:")
        || s.split(|c: char| !c.is_alphanumeric()).any(|v| v == "TBD")
}

fn severity(check: &str) -> &'static str {
    match check {
        "missing_notes" | "unsupported_embedded_font" | "missing_font" | "fallback_element" => {
            "info"
        }
        _ => "warning",
    }
}

/// A SmartArt drawing shape, or a group of them, with a placeholder in its text.
fn drawn_token(s: &ShapeNode) -> bool {
    match &s.kind {
        ShapeKind::Shape { text: Some(b), .. } => token(&plain(b)),
        ShapeKind::Group { children, .. } => children.iter().any(drawn_token),
        _ => false,
    }
}

/// The part a relationship target names, relative to its source part.
pub(crate) fn resolve_part(source: &str, target: &str) -> String {
    let mut parts: Vec<&str> = if target.starts_with('/') {
        vec![]
    } else {
        source.split('/').collect()
    };
    parts.pop();
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    parts.join("/")
}

/// The axis-aligned box `[x0, y0, x1, y1]` a `cx` by `cy` frame covers under `m`.
fn bounds(m: &Affine2D, cx: i64, cy: i64) -> [f64; 4] {
    let (w, h) = (cx as f64, cy as f64);
    let corners = [(0., 0.), (w, 0.), (0., h), (w, h)].map(|(x, y)| m.apply_point(x, y));
    let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for (x, y) in corners {
        b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
    }
    b
}

fn covers(outer: &[f64; 4], inner: &[f64; 4]) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && outer[2] >= inner[2] && outer[3] >= inner[3]
}

/// `a:fontRef`: the default text color and theme font of a shape's text, as
/// the scene reads it.
fn font_style(style: &ShapeStyleRef) -> Option<TextStyle> {
    let set = match style.font_ref.idx {
        FontCollection::Major => Some("+mj"),
        FontCollection::Minor => Some("+mn"),
        FontCollection::None => None,
    };
    if set.is_none() && style.font_ref.color.is_none() {
        return None;
    }
    Some(TextStyle {
        fill: style.font_ref.color.clone().map(FillSpec::Solid),
        latin: set.map(|p| format!("{p}-lt")),
        ea: set.map(|p| format!("{p}-ea")),
        cs: set.map(|p| format!("{p}-cs")),
        ..Default::default()
    })
}

pub struct SlideAudit<'a> {
    deck: &'a PptxDeck,
    slide: &'a SlideInfo,
    size: &'a SlideSize,
    inherit: &'a Inheritance,
    styles: &'a TableStyleSet,
    findings: &'a mut Vec<Finding>,
    extended: &'a mut Vec<ExtendedFinding>,
    /// Image parts for the whole deck, None for those the scene cannot draw.
    images: &'a mut HashMap<String, Option<ImageInfo>>,
    content: bool,
    /// Shape `lstStyle` cascades by shape ID.
    lists: HashMap<u32, TextStyleCascade>,
    /// Opaque areas drawn so far, in slide EMU, with their color when solid.
    cards: Vec<([f64; 4], Option<RgbaColor>)>,
    /// Font families visible text asks for, with the first shape asking.
    families: Vec<(String, u32)>,
    drawn: Vec<Drawn>,
}

impl SlideAudit<'_> {
    pub fn run(deck: &PptxDeck) -> Result<AuditReport> {
        Self::run_with_fonts(deck, &mut font_system(), None).map(|r| r.expect("uncancelled audit"))
    }

    /// [SlideAudit::run] with the caller's fonts. None once `cancel` returns true.
    pub(crate) fn run_with_fonts(
        deck: &PptxDeck,
        fonts: &mut FontSystem,
        cancel: Option<&dyn Fn() -> bool>,
    ) -> Result<Option<AuditReport>> {
        let cancelled = || cancel.is_some_and(|c| c());
        let mut findings = vec![];
        let loaded = if deck.embedded_fonts().unwrap_or_default().is_empty() {
            vec![]
        } else {
            load_and_inspect_embedded_fonts(deck, fonts.db_mut())
        };
        let installed: HashSet<String> = fonts
            .db()
            .faces()
            .flat_map(|f| f.families.iter().map(|(n, _)| n.to_ascii_lowercase()))
            .collect();
        let styles = deck.table_styles()?.unwrap_or_default();
        let mut checked = HashSet::new();
        let mut images = HashMap::new();
        let mut media = MediaCache::new();
        let mut extended = vec![];
        let mut missing = MissingGlyphs::default();
        for slide in deck.slides() {
            if cancelled() {
                return Ok(None);
            }
            let (shapes, inherit) = deck.shapes_with_inheritance(slide.slide_id)?;
            let mut audit = SlideAudit {
                deck,
                slide,
                size: &deck.summary().slide_size,
                inherit: &inherit,
                styles: &styles,
                findings: &mut findings,
                extended: &mut extended,
                images: &mut images,
                content: false,
                lists: HashMap::new(),
                cards: vec![],
                families: vec![],
                drawn: vec![],
            };
            let links = audit.slide_xml()?;
            for shape in &shapes {
                audit.shape(shape, Affine2D::identity())
            }
            for (id, message) in links {
                audit.add(id, "broken_link", &message, None)
            }
            let scene =
                SlideScene::from_parts_no_fonts(deck, slide.slide_id, fonts, &inherit, &shapes)?;
            missing.merge(&scene.missing_glyphs);
            audit.occlusion(&scene, fonts, &mut media);
            for overflow in scene.overflows {
                audit.add(
                    Some(overflow.shape_id),
                    "text_overflow",
                    &format!(
                        "Text height {:.2} pt exceeds the {:.2} pt inner box by {:.2} pt",
                        overflow.content_height_pt, overflow.box_height_pt, overflow.overflow_pt
                    ),
                    None,
                );
            }
            for (family, id) in std::mem::take(&mut audit.families) {
                if checked.insert(family.to_lowercase())
                    && !STOCK_FACES.iter().any(|f| f.eq_ignore_ascii_case(&family))
                    && !installed.contains(&family.to_ascii_lowercase())
                {
                    audit.add(
                        Some(id),
                        "missing_font",
                        &format!("Font \"{family}\" is neither installed nor embedded; its text falls back to another font"),
                        None,
                    )
                }
            }
            let notes = deck
                .notes(slide.slide_id)?
                .map(|n| plain(&n.body))
                .unwrap_or_default();
            if token(&notes) {
                audit.add(
                    None,
                    "unreplaced_token",
                    "Unresolved placeholder in notes",
                    None,
                )
            }
            if !slide.hidden {
                if !audit.content {
                    audit.add(None, "empty_slide", "Slide has no visible content", None)
                }
                if notes.trim().is_empty() {
                    audit.add(None, "missing_notes", "No speaker notes", None)
                }
            }
        }
        if cancelled() {
            return Ok(None);
        }
        let (slide_id, slide_index) = deck
            .slides()
            .first()
            .map_or((0, 0), |s| (s.slide_id, s.index));
        let mut seen = BTreeSet::new();
        for (font, decode_err) in loaded {
            let why = match decode_err {
                Some(EmbeddedFontStatus::UnsupportedMtx) => {
                    "is compressed with MicroType Express, which is not decoded"
                }
                Some(EmbeddedFontStatus::Unrecognized) => {
                    "is not a font container the renderer reads"
                }
                _ => continue,
            };
            if seen.insert((font.typeface.clone(), font.part_path.clone())) {
                findings.push(Finding {
                    slide_id,
                    slide_index,
                    shape_id: None,
                    check: "unsupported_embedded_font",
                    severity: severity("unsupported_embedded_font"),
                    message: format!(
                        "Embedded font \"{}\" ({}) {why}; its text falls back to another font",
                        font.typeface, font.part_path
                    ),
                    contrast_ratio: None,
                })
            }
        }
        let info = findings.iter().filter(|f| f.severity == "info").count();
        Ok(Some(AuditReport {
            checks_run: CHECKS.map(String::from).into(),
            fidelity_checks_run: FIDELITY_CHECKS.map(String::from).into(),
            summary: Summary {
                slides: deck.slides().len(),
                warnings: findings.len() - info,
                info,
            },
            findings,
            package_findings: vec![],
            extended_findings: extended,
            warnings: missing.warnings(),
        }))
    }

    fn add(
        &mut self,
        shape_id: Option<u32>,
        check: &'static str,
        message: &str,
        contrast_ratio: Option<f64>,
    ) {
        self.findings.push(Finding {
            slide_id: self.slide.slide_id,
            slide_index: self.slide.index,
            shape_id,
            check,
            severity: severity(check),
            message: message.into(),
            contrast_ratio,
        })
    }

    /// What the engine leaves in the slide XML, read as the scene reads it:
    /// shape `lstStyle` cascades, and links, of which the broken ones return.
    fn slide_xml(&mut self) -> Result<Vec<(Option<u32>, String)>> {
        let parts = WorkingParts::new(self.deck.package());
        let part = &self.inherit.part_path;
        let root = xml_util::parse(&parts.read_utf8(part)?)?;
        let rels = parts.read_rels(part)?;
        let mut broken = vec![];
        let mut nodes: Vec<(&Element, Option<u32>)> = vec![(&root, None)];
        while let Some((el, shape)) = nodes.pop() {
            let shape = el
                .children
                .iter()
                .find_map(|c| c.p("cNvPr"))
                .and_then(|nv| nv.num("id"))
                .or(shape);
            if let (Some(id), Some(list)) = (
                shape,
                el.p("txBody")
                    .and_then(|t| t.a("lstStyle"))
                    .filter(|l| !l.children.is_empty()),
            ) {
                let mut cascade = self.inherit.default_style.clone();
                cascade.apply_list(list);
                self.lists.insert(id, cascade);
            }
            if el.uri == NS_DML && matches!(el.name.as_str(), "hlinkClick" | "hlinkHover") {
                let rid = el.attr_ns(NS_REL, "id").unwrap_or_default();
                let rel = rels
                    .iter()
                    .find(|r| r.id == rid)
                    .map(|r| (r.is_external(), r.target.as_str()));
                let action = el.attr("action").unwrap_or_default();
                if let Some(why) = self.link_problem(action, rid, rel) {
                    if !broken.contains(&(shape, why.clone())) {
                        broken.push((shape, why))
                    }
                }
            }
            nodes.extend(el.children.iter().rev().map(|c| (c, shape)));
        }
        Ok(broken)
    }

    /// Why a link goes nowhere: a relationship that is missing, an empty or
    /// script address, or a target part, or slide, the deck does not have.
    fn link_problem(&self, action: &str, rid: &str, rel: Option<(bool, &str)>) -> Option<String> {
        // Built-in actions, such as the next slide, name no relationship.
        if rid.is_empty() {
            return None;
        }
        let Some((external, target)) = rel else {
            return Some(format!("Link relationship {rid} is missing"));
        };
        if external {
            let url = target.trim();
            return if url.is_empty() {
                Some("Link has an empty address".into())
            } else if url.chars().any(char::is_control)
                || url
                    .get(..11)
                    .is_some_and(|s| s.eq_ignore_ascii_case("javascript:"))
            {
                Some(format!("Link address {url:?} is not a valid target"))
            } else {
                None
            };
        }
        let path = resolve_part(&self.inherit.part_path, target);
        let has = |p: &str| p.eq_ignore_ascii_case(&path);
        if !self.deck.package().entry_names().iter().any(|n| has(n)) {
            return Some(format!("Link target {path} is not in the package"));
        }
        (action == "ppaction://hlinksldjump"
            && !self.deck.slides().iter().any(|s| has(&s.part_path)))
        .then(|| format!("Slide jump target {path} is not a slide of this deck"))
    }

    fn shape(&mut self, s: &ShapeNode, parent: Affine2D) {
        let picture = matches!(s.kind, ShapeKind::Picture { .. });
        if (picture
            || matches!(
                s.kind,
                ShapeKind::GraphicFrame(GraphicFrameKind::Chart(_) | GraphicFrameKind::Table(_))
            ))
            && [s.alt_desc.as_deref(), s.alt_title.as_deref()]
                .iter()
                .all(|v| v.unwrap_or_default().trim().is_empty())
        {
            self.add(
                Some(s.id),
                "missing_alt",
                "Add a description or title",
                None,
            )
        }
        // The slide box, and whether the shape stays axis-aligned on the slide.
        let frame = s.raw_xfrm.or(s.effective_xfrm).map(|t| {
            let m = Affine2D::from_shape_xfrm(&t).then(&parent);
            let upright =
                m.b.abs() < 1e-9 && m.c.abs() < 1e-9 || m.a.abs() < 1e-9 && m.d.abs() < 1e-9;
            (bounds(&m, t.ext_cx, t.ext_cy), upright, m, t)
        });
        let area = frame.map(|f| f.0);
        if let Some(b) = area {
            self.off_slide(s.id, b, picture)
        }
        if let Some(why) = self.fallback(&s.kind) {
            self.add(Some(s.id), "fallback_element", &why, None)
        }
        let upright = frame.is_some_and(|f| f.1);
        let placed = frame.map(|(.., m, t)| (m, [t.ext_cx, t.ext_cy].map(|v| v as f32 / 12700.)));
        let size = frame.map_or([0.; 2], |(.., t)| [t.ext_cx, t.ext_cy].map(|v| v as f64));
        match &s.kind {
            ShapeKind::Shape {
                geom,
                fill,
                line,
                text,
                ..
            } => {
                let inherit = self.inherit;
                let ph = inherit
                    .placeholder_props
                    .iter()
                    .find(|p| p.shape_id == s.id);
                let style = s.style.as_ref().or(ph.and_then(|p| p.style.as_ref()));
                let fill = self.style_fill(fill, ph, style);
                let filled = !matches!(fill, FillSpec::None | FillSpec::Inherit | FillSpec::Group);
                let own_line = line.as_deref().or(ph.and_then(|p| p.line.as_ref()));
                self.content |= filled || self.has_line(own_line, style);
                if let Some((m, [w, h])) = placed {
                    let ph_geom = ph.and_then(|p| p.geom.clone());
                    let ph_geom = ph_geom.map(|name| ShapeGeom::Preset {
                        name,
                        av_lst: vec![],
                    });
                    let g = shape_geom(geom.as_ref().or(ph_geom.as_ref()), "rect", w, h);
                    let filled = self.fill_alpha(&fill) > 0.;
                    self.drawn(s.id, &g.outline(), &m, Content::Text { filled });
                }
                self.adjusts(s.id, geom.as_ref(), size);
                if let Some(body) = text {
                    let bg = if filled {
                        self.solid(&fill)
                    } else {
                        self.behind(area)
                    };
                    let font = style.and_then(font_style);
                    let cascade = inherit
                        .placeholders
                        .iter()
                        .find(|p| p.shape_id == s.id)
                        .map(|p| &p.styles)
                        .or_else(|| self.lists.get(&s.id))
                        .unwrap_or(&inherit.default_style)
                        .clone();
                    self.text(s.id, body, bg, font.as_ref(), &cascade);
                }
                let rect = match geom {
                    Some(ShapeGeom::Preset { name, .. }) => {
                        matches!(name.as_str(), "rect" | "roundRect")
                    }
                    Some(_) => false,
                    None => ph
                        .and_then(|p| p.geom.as_deref())
                        .is_none_or(|g| matches!(g, "rect" | "roundRect")),
                };
                if let (Some(b), true, true, true) = (area, filled, rect, upright) {
                    self.cards.push((b, self.solid(&fill)))
                }
            }
            ShapeKind::Picture {
                part_path,
                svg_part_path,
                crop,
                geom,
                effects,
                ..
            } => {
                self.content = true;
                self.adjusts(s.id, geom.as_ref(), size);
                if let Some((m, [w, h])) = placed {
                    let part = svg_part_path.as_deref().unwrap_or(part_path);
                    let path = shape_geom(geom.as_ref(), "rect", w, h).outline();
                    self.drawn(s.id, &path, &m, Content::Picture);
                    let ext = frame.map(|f| f.3).unwrap_or_default();
                    let ext = Extent {
                        width: ext.ext_cx,
                        height: ext.ext_cy,
                    };
                    let scale = [m.a.hypot(m.b), m.c.hypot(m.d)];
                    self.aspect(s.id, part, *crop, effects, ext, scale);
                }
                if let (Some(b), true) = (area, upright) {
                    self.cards.push((b, None))
                }
            }
            ShapeKind::Connector { geom, .. } => {
                self.content = true;
                self.adjusts(s.id, geom.as_ref(), size);
            }
            ShapeKind::Ink { strokes, .. } => self.content |= !strokes.is_empty(),
            ShapeKind::Group {
                children,
                child_frame,
            } => {
                let group = match (s.raw_xfrm, s.effective_xfrm) {
                    (Some(x), _) => compose_group_affine(&parent, &x, child_frame),
                    (None, Some(x)) => Affine2D::from_shape_xfrm(&x).then(&parent),
                    (None, None) => parent,
                };
                for child in children {
                    self.shape(child, group)
                }
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::Table(t)) => {
                self.content = true;
                self.frame(s.id, placed);
                self.table(s.id, t, area)
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::Chart(c)) => {
                self.content = true;
                self.frame(s.id, placed);
                let labels = c
                    .title
                    .iter()
                    .chain(c.axes.iter().filter_map(|a| a.title.as_ref()))
                    .chain(c.series.iter().flat_map(|s| {
                        once(&s.name)
                            .chain(&s.categories)
                            .chain(s.multi_level_categories.iter().flatten())
                    }));
                if labels.into_iter().any(|t| token(t)) {
                    self.add(
                        Some(s.id),
                        "unreplaced_token",
                        "Unresolved placeholder in chart text",
                        None,
                    )
                }
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::SmartArt {
                nodes,
                fallback_shapes,
                ..
            }) => {
                self.content |= !nodes.is_empty() || !fallback_shapes.is_empty();
                if nodes.iter().any(|n| token(&n.text)) || fallback_shapes.iter().any(drawn_token) {
                    self.add(
                        Some(s.id),
                        "unreplaced_token",
                        "Unresolved placeholder in diagram text",
                        None,
                    )
                }
            }
            ShapeKind::GraphicFrame(_) => self.content = true,
        }
    }

    fn off_slide(&mut self, id: u32, [x0, y0, x1, y1]: [f64; 4], picture: bool) {
        let (w, h) = (self.size.cx_emu as f64, self.size.cy_emu as f64);
        // Rotation leaves noise far below one EMU.
        let out = x0 < -0.5 || y0 < -0.5 || x1 > w + 0.5 || y1 > h + 0.5;
        let covered = (x1.min(w) - x0.max(0.)).max(0.) * (y1.min(h) - y0.max(0.)).max(0.);
        if out && !(picture && covered >= 0.95 * w * h) {
            self.add(
                Some(id),
                "shape_off_slide",
                "Shape extends past the slide edge",
                None,
            )
        }
    }

    /// Why the scene draws a placeholder card, or nothing, for an element.
    fn fallback(&mut self, kind: &ShapeKind) -> Option<String> {
        Some(match kind {
            ShapeKind::Picture {
                part_path,
                svg_part_path,
                ..
            } => {
                let part = svg_part_path.as_deref().unwrap_or(part_path);
                if self.readable(part) {
                    return None;
                }
                format!("Picture image \"{part}\" is missing or unreadable; nothing is drawn")
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::SmartArt {
                fallback_shapes, ..
            }) if fallback_shapes.is_empty() => {
                "SmartArt has no drawing to show; a labelled card is drawn".into()
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::Ole(OleNode { preview_pic, .. })) => {
                match preview_pic.as_deref().map(|p| &p.kind) {
                    Some(ShapeKind::Picture { part_path, .. }) if self.readable(part_path) => {
                        return None
                    }
                    Some(ShapeKind::Picture { part_path, .. }) => format!(
                        "Embedded object preview \"{part_path}\" is missing or unreadable; nothing is drawn"
                    ),
                    _ => "Embedded object has no preview image; a labelled card is drawn".into(),
                }
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::Chart(c)) if c.kind == ChartKind::Unsupported => {
                let family = c.raw_family.as_deref().filter(|f| !f.is_empty());
                format!(
                    "Chart type {} is not drawn; a labelled card is drawn",
                    family.unwrap_or("(unknown)")
                )
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::Unknown { uri }) => {
                format!("Graphic frame content {uri} is not drawn; a labelled card is drawn")
            }
            _ => return None,
        })
    }

    /// Whether the scene can draw an image part: a vector part it converts, or a
    /// raster the renderer decodes.
    fn readable(&mut self, part: &str) -> bool {
        self.image(part).is_some()
    }

    fn image(&mut self, part: &str) -> Option<&ImageInfo> {
        let deck = self.deck;
        let image = self.images.entry(part.into());
        image.or_insert_with(|| image_info(deck, part)).as_ref()
    }

    /// The fill a shape draws: its own, its placeholder's, then `p:style`'s.
    fn style_fill(
        &self,
        own: &FillSpec,
        ph: Option<&PlaceholderProps>,
        style: Option<&ShapeStyleRef>,
    ) -> FillSpec {
        if *own != FillSpec::Inherit {
            return own.clone();
        }
        if let Some(f) = ph.map(|p| &p.fill).filter(|f| **f != FillSpec::Inherit) {
            return f.clone();
        }
        match style.and_then(|s| {
            self.inherit
                .theme
                .resolve_style_matrix(StyleMatrix::Fill, &s.fill_ref)
        }) {
            Some(ThemeStyle::Fill(f)) => f,
            _ => FillSpec::Inherit,
        }
    }

    /// Whether a shape draws an outline: its own or placeholder `a:ln`, with
    /// what that leaves out taken from `a:lnRef`.
    fn has_line(&self, own: Option<&LineSpec>, style: Option<&ShapeStyleRef>) -> bool {
        let theme = match style.and_then(|s| {
            self.inherit
                .theme
                .resolve_style_matrix(StyleMatrix::Line, &s.ln_ref)
        }) {
            Some(ThemeStyle::Line(l)) => Some(l),
            _ => None,
        };
        let (fill, width) = match (own, &theme) {
            (Some(o), t) => (
                match t {
                    Some(t) if o.fill == FillSpec::Inherit => &t.fill,
                    _ => &o.fill,
                },
                o.width_emu.or(t.as_ref().and_then(|t| t.width_emu)),
            ),
            (None, Some(t)) => (&t.fill, t.width_emu),
            (None, None) => return false,
        };
        *fill != FillSpec::None && width != Some(0)
    }

    /// The color under an area without a fill of its own: the topmost earlier
    /// card covering it, else the slide background over white. None if unknown.
    fn behind(&self, area: Option<[f64; 4]>) -> Option<RgbaColor> {
        if let Some((_, color)) =
            area.and_then(|a| self.cards.iter().rev().find(|(c, _)| covers(c, &a)))
        {
            return *color;
        }
        match &self.inherit.background {
            Some(b) => b.effective_color.filter(|c| c.a == 255),
            None => Some(WHITE),
        }
    }

    /// Cells by their table style, over the table's background. Cells merged
    /// into another draw nothing.
    fn table(&mut self, id: u32, t: &TableData, area: Option<[f64; 4]>) {
        let (inherit, styles) = (self.inherit, self.styles);
        let behind = match resolve_table_background(styles, Some(&inherit.theme), t) {
            Some(f) if !matches!(f, FillSpec::None | FillSpec::Inherit) => self.solid(&f),
            _ => self.behind(area),
        };
        for (r, row) in t.rows.iter().enumerate() {
            for (c, cell) in row.cells.iter().enumerate() {
                if cell.v_merge || cell.h_merge {
                    continue;
                }
                let style = resolve_cell_style_with_theme(
                    styles,
                    Some(&inherit.theme),
                    Some(&inherit.color_map),
                    t,
                    r,
                    c,
                );
                let bg = match &style.fill {
                    FillSpec::None | FillSpec::Inherit => behind,
                    f => self.solid(f),
                };
                // Table text takes no placeholder or shape lists.
                self.text(
                    id,
                    &cell.text,
                    bg,
                    Some(&style.text),
                    &inherit.default_style,
                );
            }
        }
    }

    fn solid(&self, fill: &FillSpec) -> Option<RgbaColor> {
        match fill {
            FillSpec::Solid(c) => self
                .inherit
                .theme
                .resolve(c, &self.inherit.color_map, None)
                .filter(|c| c.a == 255),
            _ => None,
        }
    }

    /// The color the scene paints a run in: its own fill, else the theme's link
    /// color for a link, else the first fill of paragraph, shape style and list
    /// level, else `tx1`. None for gradient, translucent or no fill.
    fn ink(&self, styles: &[&TextStyle; 4], link: bool) -> Option<RgbaColor> {
        let fill = match &styles[0].fill {
            Some(f) => Some(f),
            None if link => None,
            None => styles[1..].iter().find_map(|s| s.fill.as_ref()),
        };
        match fill {
            Some(f) => self.solid(f),
            None => self.solid(&FillSpec::Solid(ColorSpec::Scheme(
                if link { "hlink" } else { "tx1" }.into(),
                vec![],
            ))),
        }
    }

    /// The face the scene asks for, for text in `script`: theme tokens resolve
    /// per script, and East Asian and complex script text follows the major
    /// fonts of a title.
    fn family(&self, styles: &[&TextStyle; 4], script: &str) -> Option<String> {
        let latin = styles
            .iter()
            .find_map(|s| s.latin.as_deref())
            .unwrap_or("+mn-lt");
        let set = if latin.starts_with("+mj") {
            "+mj"
        } else {
            "+mn"
        };
        let (face, kind) = match script {
            "Latn" => (Some(latin), "lt"),
            "Hang" | "Jpan" | "Hans" | "Hant" => {
                (styles.iter().find_map(|s| s.ea.as_deref()), "ea")
            }
            _ => (styles.iter().find_map(|s| s.cs.as_deref()), "cs"),
        };
        let theme = &self.inherit.theme;
        match face {
            Some(f) if !f.starts_with('+') => Some(f),
            Some(token) => theme.font(token, script),
            None => theme.font(&format!("{set}-{kind}"), script),
        }
        .filter(|f| !f.is_empty())
        .map(Into::into)
    }

    /// `extra` sits between the paragraph and its list level: a table cell's
    /// text style, or a shape's `a:fontRef`.
    fn text(
        &mut self,
        id: u32,
        body: &TextBody,
        bg: Option<RgbaColor>,
        extra: Option<&TextStyle>,
        cascade: &TextStyleCascade,
    ) {
        let text = plain(body);
        if text.trim().is_empty() {
            return;
        }
        self.content = true;
        if token(&text) {
            self.add(
                Some(id),
                "unreplaced_token",
                "Unresolved placeholder in text",
                None,
            )
        }
        let empty = TextStyle::default();
        let extra = extra.unwrap_or(&empty);
        for p in &body.paragraphs {
            let base = &cascade.levels[usize::from(p.level).min(8)];
            for r in &p.runs {
                if r.text.trim().is_empty() {
                    continue;
                }
                let styles = [&r.style, &p.style, extra, base];
                let lang = styles.iter().find_map(|s| s.lang.as_deref());
                let scripts: BTreeSet<_> = r.text.chars().filter_map(|c| script(c, lang)).collect();
                let families: Vec<_> = scripts
                    .into_iter()
                    .filter_map(|s| self.family(&styles, s))
                    .collect();
                for family in families {
                    if !self.families.iter().any(|(f, _)| *f == family) {
                        self.families.push((family, id))
                    }
                }
                let (Some(bg), Some(fg)) = (bg, self.ink(&styles, r.hyperlink.is_some())) else {
                    continue;
                };
                let (a, b) = (luminance(bg), luminance(fg));
                let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                let size = styles
                    .iter()
                    .find_map(|s| s.size_100pt.filter(|v| *v > 0))
                    .unwrap_or(1800);
                let bold = styles.iter().find_map(|s| s.bold).unwrap_or(false);
                let threshold = if size >= 1800 || (bold && size >= 1400) {
                    3.0
                } else {
                    4.5
                };
                if ratio < threshold {
                    self.add(
                        Some(id),
                        "low_contrast",
                        &format!("Contrast {ratio:.2}:1 is below {threshold:.1}:1"),
                        Some(ratio),
                    )
                }
            }
        }
    }
}
