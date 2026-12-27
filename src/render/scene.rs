//! Display list in points (top left origin, Y down). Rectangles are [x, y, width, height].
use super::{
    fonts::{MissingGlyphs, NO_FONTS},
    geom_paths::{self as geom, PathCmd, PathFillMode},
    text_layout::TextBoxMeasure,
    ImageEffects, ImageTile, Reflection,
};
use bitefoundry_pptx::{
    inherit::PlaceholderProps,
    shapes::{compose_group_affine, Affine2D},
    tables::{resolve_cell_style_with_theme, CellStyle, TableStyleSet},
    theme::{StyleMatrix, ThemeStyle},
    *,
};
use cosmic_text::{fontdb, FontSystem, LayoutGlyph};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ops::Range,
    sync::Arc,
};

/// [a, b, c, d, tx, ty] maps (x,y) to (ax+cy+tx, bx+dy+ty).
pub type SceneAffine = [f32; 6];
pub type Color = [u8; 4];

#[derive(Clone, Debug)]
pub enum SceneFill {
    Solid(Color),
    LinearGradient {
        start: [f32; 2],
        end: [f32; 2],
        stops: Vec<(f32, Color)>,
    },
    RadialGradient {
        center: [f32; 2],
        radius: f32,
        stops: Vec<(f32, Color)>,
    },
}
#[derive(Clone, Copy, Debug)]
pub enum StrokeCap {
    Butt,
    Square,
    Round,
}
#[derive(Clone, Copy, Debug)]
pub enum StrokeJoin {
    Miter,
    Bevel,
    Round,
}

#[derive(Clone, Debug)]
pub struct ShapedTextRun {
    pub baseline: [f32; 2],
    pub glyphs: Vec<LayoutGlyph>,
    pub font_id: fontdb::ID,
    pub size_pt: f32,
    pub color: Color,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    /// UTF-8 range in the body (paragraphs separated by LF, excluding generated bullets).
    pub source_byte_span: Range<usize>,
    pub text: String,
}
/// Bitmap effects rasterized by [super::effect_pixmap].
#[derive(Clone, Debug, PartialEq)]
pub enum SceneEffect {
    OuterShadow {
        color: Color,
        blur_pt: f32,
        offset: [f32; 2],
    },
    InnerShadow {
        color: Color,
        blur_pt: f32,
        offset: [f32; 2],
    },
    Glow {
        color: Color,
        radius_pt: f32,
    },
}
#[derive(Clone, Debug)]
pub enum SceneOp {
    PushTransform(SceneAffine),
    PopTransform,
    PushClip([f32; 4]),
    PushClipPath(Vec<PathCmd>),
    PopClip,
    FillPath {
        path: Vec<PathCmd>,
        fill: SceneFill,
        even_odd: bool,
    },
    /// `a:pattFill`: [super::pattern_bits] tiles at 0.75 pt per pattern pixel.
    PatternFill {
        path: Vec<PathCmd>,
        preset: String,
        fg: Color,
        bg: Color,
    },
    StrokePath {
        path: Vec<PathCmd>,
        color: Color,
        width_pt: f32,
        dash: Option<Vec<f32>>,
        cap: StrokeCap,
        join: StrokeJoin,
    },
    GradientStroke {
        path: Vec<PathCmd>,
        fill: SceneFill,
        width_pt: f32,
        dash: Option<Vec<f32>>,
        cap: StrokeCap,
        join: StrokeJoin,
    },
    EffectLayer {
        path: Vec<PathCmd>,
        effect: SceneEffect,
    },
    /// Offscreen shape layer in local points for `a:softEdge` and `a:reflection`.
    FilteredGroup {
        rect_pt: [f32; 4],
        outline: Vec<PathCmd>,
        soft_edge_pt: Option<f32>,
        reflection: Option<Reflection>,
        ops: Vec<SceneOp>,
    },
    DrawImage {
        media_part: String,
        rect_pt: [f32; 4],
        src_crop: Option<CropRect>,
        opacity: f32,
        effects: ImageEffects,
    },
    /// SVG pictures, and EMF and WMF converted to SVG.
    DrawSvg {
        svg: Arc<[u8]>,
        rect_pt: [f32; 4],
        src_crop: Option<CropRect>,
        opacity: f32,
    },
    DrawText {
        shape_id: u32,
        box_pt: [f32; 4],
        runs: Vec<ShapedTextRun>,
        measure: TextBoxMeasure,
    },
}
#[derive(Clone, Debug)]
pub struct LinkRegion {
    pub rect_pt: [f32; 4],
    pub transform: SceneAffine,
    pub target: HyperlinkAction,
}
#[derive(Clone, Debug)]
pub struct ShapeHitBounds {
    pub shape_id: u32,
    pub local_rect_pt: [f32; 4],
    pub transform: SceneAffine,
    pub z_index: usize,
    pub is_text: bool,
    pub is_group: bool,
    /// Its ops in the scene, from its transform on; a group's hold those of its children.
    pub ops: Range<usize>,
}
#[derive(Clone, Debug)]
pub struct TextOverflowInfo {
    pub shape_id: u32,
    pub box_height_pt: f32,
    pub content_height_pt: f32,
    pub overflow_pt: f32,
}
#[derive(Clone, Debug)]
pub struct PlaceholderGuide {
    pub kind: String,
    pub idx: Option<u32>,
    pub rect_pt: [f32; 4],
}

#[derive(Clone, Debug)]
pub struct TableCellHit {
    pub shape_id: u32,
    pub row: usize,
    pub col: usize,
    pub rect_pt: [f32; 4],
    pub transform: SceneAffine,
}

#[derive(Clone, Debug, Default)]
pub struct SlideScene {
    pub slide_id: u32,
    pub width_pt: f32,
    pub height_pt: f32,
    pub ops: Vec<SceneOp>,
    pub placeholder_guides: Vec<PlaceholderGuide>,
    pub table_cells: Vec<TableCellHit>,
    pub links: Vec<LinkRegion>,
    pub hit_bounds: Vec<ShapeHitBounds>,
    pub overflows: Vec<TextOverflowInfo>,
    /// The ops of each top-level slide shape, for build steps in the slideshow.
    pub shape_op_ranges: HashMap<u32, Range<usize>>,
    /// Shapes with `p:cNvPr/@hidden`: no ops, an empty op range and no hit bounds.
    pub hidden_shapes: BTreeSet<u32>,
    /// Text of the final layout that is drawn as empty boxes: the sum of `shape_glyphs`.
    pub missing_glyphs: MissingGlyphs,
    /// The missing glyphs of each top-level shape in drawing order, after those of the master
    /// and layout decorations under ID 0.
    pub shape_glyphs: Vec<(u32, MissingGlyphs)>,
}

pub(super) fn pt(v: i64) -> f32 {
    v as f32 / media::EMU_PER_PT as f32
}
fn matrix(m: Affine2D) -> SceneAffine {
    [
        m.a as f32,
        m.b as f32,
        m.c as f32,
        m.d as f32,
        (m.tx / 12700.) as f32,
        (m.ty / 12700.) as f32,
    ]
}
fn rgba(c: RgbaColor) -> Color {
    [c.r, c.g, c.b, c.a]
}

pub fn build_slide_scene(
    deck: &PptxDeck,
    slide_id: u32,
    fonts: &mut FontSystem,
) -> Result<SlideScene> {
    SlideScene::build(deck, slide_id, fonts)
}

impl SlideScene {
    pub fn build(deck: &PptxDeck, slide_id: u32, fonts: &mut FontSystem) -> Result<Self> {
        let (shapes, inherit) = deck.shapes_with_inheritance(slide_id)?;
        Self::from_parts(deck, slide_id, fonts, &inherit, &shapes)
    }

    pub(crate) fn from_parts(
        deck: &PptxDeck,
        slide_id: u32,
        fonts: &mut FontSystem,
        inherit: &Inheritance,
        shapes: &[ShapeNode],
    ) -> Result<Self> {
        super::text_layout::register_embedded_fonts(deck, fonts);
        Self::from_parts_no_fonts(deck, slide_id, fonts, inherit, shapes)
    }

    /// [`Self::from_parts`] for a font system that has the deck's embedded fonts.
    pub(crate) fn from_parts_no_fonts(
        deck: &PptxDeck,
        slide_id: u32,
        fonts: &mut FontSystem,
        inherit: &Inheritance,
        shapes: &[ShapeNode],
    ) -> Result<Self> {
        let size = &deck.summary().slide_size;
        let bytes = deck.read_part_cached(&inherit.part_path)?;
        let xml = slide_xml(&bytes)?;
        let mut b = Builder {
            scene: Self {
                slide_id,
                width_pt: pt(size.cx_emu),
                height_pt: pt(size.cy_emu),
                ..Self::default()
            },
            fonts,
            inherit,
            deck,
            styles: None,
            lists: HashMap::new(),
            clicks: HashMap::new(),
            is_master_decor: true,
        };
        b.background();
        for decoration in deck.master_layout_shapes(slide_id)? {
            b.shape(
                &decoration.shape,
                Affine2D::identity(),
                &decoration.owner_part,
            );
        }
        b.is_master_decor = false;
        if let Some(layout) = deck
            .layouts()
            .iter()
            .find(|l| Some(&l.part_path) == inherit.layout_part.as_ref())
        {
            for slot in &layout.placeholders {
                if inherit
                    .placeholders
                    .iter()
                    .any(|p| p.layout.as_ref() == Some(&slot.placeholder))
                {
                    continue;
                }
                if let Some(t) = slot.effective_xfrm.or(slot.raw_xfrm) {
                    b.scene.placeholder_guides.push(PlaceholderGuide {
                        kind: slot.placeholder.kind.clone(),
                        idx: slot.placeholder.idx,
                        rect_pt: [t.off_x, t.off_y, t.ext_cx, t.ext_cy].map(pt),
                    });
                }
            }
        }
        // The engine exposes run links and placeholder styles, but leaves
        // shape actions and ordinary text-box list overrides in the slide XML.
        if has_overrides(xml) {
            let root = xml_util::parse(xml)?;
            let rels = WorkingParts::new(deck.package()).read_rels(&inherit.part_path)?;
            let mut nodes = vec![&root];
            while let Some(el) = nodes.pop() {
                nodes.extend(&el.children);
                let Some(nv) = el.children.iter().find_map(|c| c.p("cNvPr")) else {
                    continue;
                };
                let Some(id) = nv.num("id") else { continue };
                if nv.flag("hidden") == Some(true) {
                    b.scene.hidden_shapes.insert(id);
                }
                if let Some(list) = el
                    .p("txBody")
                    .and_then(|t| t.a("lstStyle"))
                    .filter(|l| !l.children.is_empty())
                {
                    let mut cascade = inherit.default_style.clone();
                    cascade.apply_list(list);
                    b.lists.insert(id, cascade);
                }
                let Some(link) = nv.a("hlinkClick") else {
                    continue;
                };
                let action = link.attr("action").unwrap_or_default();
                let rid = link.attr_ns(xml_util::NS_REL, "id").unwrap_or_default();
                let rel = rels.iter().find(|r| r.id == rid);
                let target = if action == "ppaction://hlinksldjump" {
                    rel.filter(|r| !r.is_external()).and_then(|r| {
                        let path = resolve_part(&inherit.part_path, &r.target);
                        let slide = deck
                            .slides()
                            .iter()
                            .find(|s| s.part_path.eq_ignore_ascii_case(&path))?;
                        Some(HyperlinkAction::SlideJump {
                            rel_id: rid.into(),
                            target_slide_id: slide.slide_id,
                        })
                    })
                } else if action.starts_with("ppaction://") {
                    Some(HyperlinkAction::Builtin(action.into()))
                } else {
                    rel.filter(|r| r.is_external())
                        .map(|r| HyperlinkAction::External(r.target.clone()))
                };
                if let Some(target) = target {
                    b.clicks.insert(id, target);
                }
            }
        }
        for shape in shapes {
            b.top_shape(shape, &inherit.part_path);
        }
        b.finish()
    }

    fn sum_glyphs(&mut self) {
        self.missing_glyphs = MissingGlyphs::default();
        for (_, own) in &self.shape_glyphs {
            self.missing_glyphs.merge(own);
        }
    }

    /// Rebuild the ops of top-level `shape` in place, as a full build would draw it
    /// now. Ok(false) leaves the scene alone: tables, groups, charts, pictures,
    /// connectors, shapes that grow to fit text, and slides with links or list
    /// overrides need a full build.
    pub(crate) fn rebuild_shape(
        &mut self,
        deck: &PptxDeck,
        fonts: &mut FontSystem,
        inherit: &Inheritance,
        shape: &ShapeNode,
    ) -> Result<bool> {
        let id = shape.id;
        if self.hidden_shapes.contains(&id) {
            return Ok(false);
        }
        let plain = matches!(&shape.kind, ShapeKind::Shape { text, .. }
            if !text.as_ref().is_some_and(|t| t.props.autofit == Some(AutofitMode::Shape)));
        let mut hits = self
            .hit_bounds
            .iter()
            .enumerate()
            .filter(|h| h.1.shape_id == id);
        let (Some((i, _)), None) = (hits.next(), hits.next()) else {
            return Ok(false);
        };
        let old = self.shape_op_ranges.get(&id).cloned();
        let Some(old) = old.filter(|_| id != 0 && plain && self.links.is_empty()) else {
            return Ok(false);
        };
        // Empty list styles, which PowerPoint writes in text bodies, override nothing.
        let empty = |x: &str| x.matches("lstStyle").count() == x.matches("<a:lstStyle/>").count();
        let xml = deck.read_part_cached(&inherit.part_path)?;
        if slide_xml(&xml).map_or(true, |x| x.contains("hlinkClick") || !empty(x)) {
            return Ok(false);
        }
        let scene = SlideScene {
            slide_id: self.slide_id,
            ..Default::default()
        };
        let (lists, clicks) = (HashMap::new(), HashMap::new());
        let (styles, is_master_decor) = (None, false);
        let mut b = Builder {
            scene,
            fonts,
            inherit,
            deck,
            styles,
            lists,
            clicks,
            is_master_decor,
        };
        b.shape(shape, Affine2D::identity(), &inherit.part_path);
        let new = b.finish()?;
        if !new.links.is_empty() || new.hit_bounds.len() != 1 || !new.table_cells.is_empty() {
            return Ok(false);
        }
        let end = old.start + new.ops.len();
        self.ops.splice(old.clone(), new.ops);
        let hits = self.hit_bounds.iter_mut().map(|h| &mut h.ops);
        for r in (self.shape_op_ranges.values_mut().chain(hits)).filter(|r| r.start >= old.end) {
            *r = r.start - old.end + end..r.end - old.end + end;
        }
        self.shape_op_ranges.insert(id, old.start..end);
        let mut hit = new.hit_bounds[0].clone();
        hit.z_index = self.hit_bounds[i].z_index;
        hit.ops = old.start..end;
        self.hit_bounds[i] = hit;
        // Overflows stay in drawing order.
        self.overflows.retain(|o| o.shape_id != id);
        let z = |o: &TextOverflowInfo| {
            self.hit_bounds
                .iter()
                .position(|h| h.shape_id == o.shape_id)
        };
        let at = self.overflows.iter().take_while(|o| z(o) < Some(i)).count();
        self.overflows.splice(at..at, new.overflows);
        if let Some((_, own)) = self.shape_glyphs.iter_mut().find(|g| g.0 == id) {
            *own = new.missing_glyphs;
        }
        self.sum_glyphs();
        Ok(true)
    }

    /// A slide master or layout drawn alone for the master view: a layout over
    /// its master's decorations, with its own placeholders visible and selectable.
    pub fn build_part_no_fonts(
        deck: &PptxDeck,
        part_path: &str,
        fonts: &mut FontSystem,
    ) -> Result<Self> {
        let (shapes, inherit) = read_part_shapes(deck, part_path)?;
        let size = &deck.summary().slide_size;
        let mut b = Builder {
            scene: Self {
                width_pt: pt(size.cx_emu),
                height_pt: pt(size.cy_emu),
                hidden_shapes: hidden_shape_ids(deck, part_path),
                ..Self::default()
            },
            fonts,
            inherit: &inherit,
            deck,
            styles: None,
            lists: HashMap::new(),
            clicks: HashMap::new(),
            is_master_decor: true,
        };
        b.background();
        let master = inherit.master_part.as_deref().filter(|m| *m != part_path);
        if let Some(master) = master.filter(|_| inherit.visibility.show_master_sp) {
            for shape in read_part_shapes(deck, master)?.0 {
                if shape.placeholder.is_none() {
                    b.shape(&shape, Affine2D::identity(), master);
                }
            }
        }
        b.is_master_decor = false;
        for shape in &shapes {
            if let (Some(ph), Some(t)) =
                (&shape.placeholder, shape.raw_xfrm.or(shape.effective_xfrm))
            {
                b.scene.placeholder_guides.push(PlaceholderGuide {
                    kind: ph.kind.clone(),
                    idx: ph.idx,
                    rect_pt: [t.off_x, t.off_y, t.ext_cx, t.ext_cy].map(pt),
                });
            }
            b.top_shape(shape, part_path);
        }
        b.finish()
    }
}

/// The ids of shapes in `part_path` with `p:cNvPr/@hidden`; empty, without
/// parsing, for a part that never says "hidden".
pub fn hidden_shape_ids(deck: &PptxDeck, part_path: &str) -> BTreeSet<u32> {
    let mut ids = BTreeSet::new();
    let Ok(bytes) = deck.read_part_cached(part_path) else {
        return ids;
    };
    let Some(root) = slide_xml(&bytes)
        .ok()
        .filter(|x| x.contains("hidden"))
        .and_then(|x| xml_util::parse(x).ok())
    else {
        return ids;
    };
    let mut nodes = vec![&root];
    while let Some(el) = nodes.pop() {
        nodes.extend(&el.children);
        if let Some(nv) = el.children.iter().find_map(|c| c.p("cNvPr")) {
            if let (Some(id), Some(true)) = (nv.num("id"), nv.flag("hidden")) {
                ids.insert(id);
            }
        }
    }
    ids
}

/// The shapes of a slide master or layout, placeholders included, with an
/// inheritance resolved against its own chain: the layout over its master.
pub(crate) fn read_part_shapes(
    deck: &PptxDeck,
    part_path: &str,
) -> Result<(Vec<ShapeNode>, Inheritance)> {
    let layout = deck.layouts().iter().find(|l| l.part_path == part_path);
    let master_part = layout.map_or(part_path, |l| l.master_part.as_str());
    let load = |part: &str| -> Result<xml_util::Element> {
        xml_util::parse(slide_xml(&deck.read_part_cached(part)?)?)
    };
    let root = load(part_path)?;
    let master_root = layout.map(|_| load(master_part)).transpose()?;
    let master = master_root.as_ref().unwrap_or(&root);
    let w = WorkingParts::new(deck.package());
    let theme_part = deck
        .masters()
        .iter()
        .find(|m| m.part_path == master_part)
        .and_then(|m| m.theme_part.clone());
    let theme = match &theme_part {
        Some(t) => theme::Theme::parse(&w.read_utf8(t)?)?,
        None => theme::Theme::default(),
    };
    let master_map = theme::color_map(master, &ColorMap::new(), &ColorMap::new());
    let color_map = theme::color_map(&root, &master_map, &master_map);
    // A slide on this master carries the deck's text defaults over its other style.
    let on_master = deck.slides().iter().find(|s| {
        let layout = s.layout_part.as_deref();
        deck.layouts()
            .iter()
            .any(|l| Some(l.part_path.as_str()) == layout && l.master_part == master_part)
    });
    let default_style = match on_master {
        Some(s) => deck.slide_resolved(s.slide_id)?.slide.default_style,
        None => {
            let mut base = TextStyleCascade::default();
            if let Some(other) = master.p("txStyles").and_then(|s| s.p("otherStyle")) {
                base.apply_list(other);
            }
            base
        }
    };
    let background = [(&root, part_path), (master, master_part)]
        .into_iter()
        .find_map(|(node, part)| {
            let bg = node.p("cSld")?.p("bg")?;
            Some(Background {
                part_path: part.into(),
                xml_span: bg.span,
                style_index: bg.p("bgRef").and_then(|r| r.num("idx")),
                color: None,
                effective_color: None,
                xml: String::new(),
            })
        });
    let inherit = Inheritance {
        part_path: part_path.into(),
        layout_part: None,
        master_part: Some(master_part.into()),
        theme_part,
        theme,
        color_map,
        visibility: SlideVisibility {
            show_master_sp: root.flag("showMasterSp").unwrap_or(true),
            show_layout_sp: true,
        },
        background,
        placeholders: layout.map(|l| l.placeholders.clone()).unwrap_or_default(),
        default_style,
        ..Inheritance::default()
    };
    let slide_ids: BTreeMap<String, u32> = deck
        .slides()
        .iter()
        .map(|s| (s.part_path.clone(), s.slide_id))
        .collect();
    let shapes = shapes::read_shapes(&w, part_path, &inherit, &slide_ids)?;
    Ok((shapes, inherit))
}

fn slide_xml(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|e| PptxError::InvalidPptx(e.to_string()))
}

/// Shape actions and text-box list overrides, which only the slide XML holds.
fn has_overrides(xml: &str) -> bool {
    xml.contains("hlinkClick") || xml.contains("lstStyle") || xml.contains("hidden")
}

pub(super) struct Builder<'a> {
    pub scene: SlideScene,
    pub fonts: &'a mut FontSystem,
    pub inherit: &'a Inheritance,
    pub(super) deck: &'a PptxDeck,
    /// Read with the first table.
    styles: Option<TableStyleSet>,
    pub lists: HashMap<u32, TextStyleCascade>,
    clicks: HashMap<u32, HyperlinkAction>,
    /// Drawing shapes from another part (master and layout decorations, SmartArt
    /// drawings), whose IDs are not the slide's shape IDs.
    pub(super) is_master_decor: bool,
}

impl Builder<'_> {
    /// The scene, unless it had text and there is no font to draw it with.
    fn finish(mut self) -> Result<SlideScene> {
        let decorations = std::mem::take(&mut self.scene.missing_glyphs);
        self.scene.shape_glyphs.insert(0, (0, decorations));
        self.scene.sum_glyphs();
        if self.scene.missing_glyphs.no_fonts {
            return Err(PptxError::Unsupported(NO_FONTS.into()));
        }
        Ok(self.scene)
    }

    pub(super) fn color(&self, spec: &ColorSpec) -> Option<Color> {
        self.inherit
            .theme
            .resolve(spec, &self.inherit.color_map, None)
            .map(rgba)
    }
    pub(super) fn ink(&self, fill: &FillSpec) -> Option<Color> {
        match fill {
            FillSpec::Solid(c) | FillSpec::Pattern { fg: Some(c), .. } => self.color(c),
            FillSpec::Gradient { stops, .. } => self.color(&stops.first()?.1),
            _ => None,
        }
    }
    pub(super) fn solid(&mut self, path: Vec<PathCmd>, color: Color) {
        self.scene.ops.push(SceneOp::FillPath {
            path,
            fill: SceneFill::Solid(color),
            even_odd: false,
        });
    }
    /// The first background in the slide, layout, master chain that fills,
    /// over white so translucent fills composite as in PowerPoint.
    fn background(&mut self) {
        let r = [0., 0., self.scene.width_pt, self.scene.height_pt];
        self.solid(geom::rect(r), [255; 4]);
        let inherit = self.inherit;
        let Some(bg) = &inherit.background else {
            return;
        };
        let chain: Vec<&String> = [
            Some(&inherit.part_path),
            inherit.layout_part.as_ref(),
            inherit.master_part.as_ref(),
        ]
        .into_iter()
        .flatten()
        .collect();
        let from = chain
            .iter()
            .position(|p| **p == bg.part_path)
            .unwrap_or_default();
        let parts = WorkingParts::new(self.deck.package());
        for part in &chain[from..] {
            let Some(root) = parts
                .read_utf8(part)
                .ok()
                .and_then(|x| xml_util::parse(&x).ok())
            else {
                continue;
            };
            let Some(node) = root.p("cSld").and_then(|c| c.p("bg")) else {
                continue;
            };
            let (fill, source) = if let Some(pr) = node.p("bgPr") {
                (text::parse_fill(pr), part.as_str())
            } else if let Some(reference) = node.p("bgRef") {
                let reference = StyleMatrixRef {
                    idx: reference.num("idx").unwrap_or(0),
                    color: reference
                        .children
                        .iter()
                        .find_map(bitefoundry_pptx::theme::parse_color),
                };
                let Some(ThemeStyle::Fill(fill)) = inherit
                    .theme
                    .resolve_style_matrix(StyleMatrix::Fill, &reference)
                else {
                    continue;
                };
                (fill, inherit.theme_part.as_deref().unwrap_or(part))
            } else {
                continue;
            };
            if matches!(fill, FillSpec::None | FillSpec::Inherit) {
                continue;
            }
            self.fill(geom::rect(r), r, &fill, source, PathFillMode::Norm);
            return;
        }
    }

    fn gradient(&self, spec: &FillSpec, [x, y, w, h]: [f32; 4]) -> Option<SceneFill> {
        let FillSpec::Gradient {
            stops,
            angle_60k,
            path,
        } = spec
        else {
            return None;
        };
        let mut stops: Vec<_> = stops
            .iter()
            .filter_map(|(pos, c)| Some(((*pos as f32 / 100000.).clamp(0., 1.), self.color(c)?)))
            .collect();
        stops.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (cx, cy) = (x + w / 2., y + h / 2.);
        Some(if path.is_some() {
            SceneFill::RadialGradient {
                center: [cx, cy],
                radius: w.hypot(h) / 2.,
                stops,
            }
        } else {
            let (s, c) = (angle_60k.unwrap_or_default() as f32 / 60000.)
                .to_radians()
                .sin_cos();
            let r = (c.abs() * w + s.abs() * h) / 2.;
            SceneFill::LinearGradient {
                start: [cx - c * r, cy - s * r],
                end: [cx + c * r, cy + s * r],
                stops,
            }
        })
    }

    fn fill(
        &mut self,
        path: Vec<PathCmd>,
        rect_pt: [f32; 4],
        spec: &FillSpec,
        source: &str,
        mode: PathFillMode,
    ) {
        if mode == PathFillMode::None {
            return;
        }
        let fill = match spec {
            FillSpec::Gradient { .. } => match self.gradient(spec, rect_pt) {
                Some(f) => f,
                None => return,
            },
            FillSpec::Blip { rel_id, crop } => {
                let media_part = WorkingParts::new(self.deck.package())
                    .read_rels(source)
                    .ok()
                    .and_then(|rels| {
                        rels.into_iter()
                            .find(|r| r.id == *rel_id && !r.is_external())
                    })
                    .map(|r| resolve_part(source, &r.target))
                    .unwrap_or_default();
                self.image(
                    path,
                    media_part,
                    rect_pt,
                    *crop,
                    1.,
                    ImageEffects::default(),
                );
                return;
            }
            FillSpec::Pattern { preset, fg, bg } => {
                let color = |c: &Option<ColorSpec>, default| {
                    c.as_ref().and_then(|c| self.color(c)).unwrap_or(default)
                };
                let (fg, bg) = (color(fg, [0, 0, 0, 255]), color(bg, [255; 4]));
                self.scene.ops.push(SceneOp::PatternFill {
                    path,
                    preset: preset.clone(),
                    fg,
                    bg,
                });
                return;
            }
            _ => match self.ink(spec) {
                Some(c) => SceneFill::Solid(shade(c, mode)),
                None => return,
            },
        };
        self.scene.ops.push(SceneOp::FillPath {
            path,
            fill,
            even_odd: false,
        });
    }

    /// Vector parts draw as SVG, the others as rasters.
    fn image(
        &mut self,
        path: Vec<PathCmd>,
        media_part: String,
        rect_pt: [f32; 4],
        src_crop: Option<CropRect>,
        opacity: f32,
        effects: ImageEffects,
    ) {
        let clip = !path.is_empty() && path != geom::rect(rect_pt);
        if clip {
            self.scene.ops.push(SceneOp::PushClipPath(path));
        }
        self.scene
            .ops
            .push(match super::vector_media(self.deck, &media_part) {
                Some(svg) => SceneOp::DrawSvg {
                    svg,
                    rect_pt,
                    src_crop,
                    opacity,
                },
                None => SceneOp::DrawImage {
                    media_part,
                    rect_pt,
                    src_crop,
                    opacity,
                    effects,
                },
            });
        if clip {
            self.scene.ops.push(SceneOp::PopClip);
        }
    }

    pub(super) fn stroke(&mut self, path: Vec<PathCmd>, color: Color, width_pt: f32) {
        self.scene.ops.push(SceneOp::StrokePath {
            path,
            color,
            width_pt,
            dash: None,
            cap: StrokeCap::Butt,
            join: StrokeJoin::Round,
        });
    }

    fn line(&mut self, path: Vec<PathCmd>, line: &LineSpec) {
        if line.fill == FillSpec::None || path.len() < 2 {
            return;
        }
        let color = self.ink(&line.fill).unwrap_or([45, 55, 68, 255]);
        let width_pt = line.width_emu.map_or(1., pt);
        if width_pt <= 0. {
            return;
        }
        let (dash, cap, join) = geom::stroke_style(line, width_pt);
        let ends = geom::line_ends(&path, line, width_pt);
        let body = if line.head.is_some() || line.tail.is_some() {
            geom::shorten_line_ends(&path, line, width_pt)
        } else {
            path
        };
        let gradient = matches!(line.fill, FillSpec::Gradient { .. })
            .then(|| geom::to_tiny_skia_path(&body))
            .flatten()
            .and_then(|p| {
                let b = p.bounds();
                self.gradient(&line.fill, [b.left(), b.top(), b.width(), b.height()])
            });
        let bands = match line.compound {
            None | Some(LineCompound::Single) => vec![(body, width_pt)],
            Some(_) => geom::compound_strokes(&body, line, width_pt),
        };
        for (band_path, band_width) in bands {
            if band_path.len() < 2 || band_width <= 0. {
                continue;
            }
            self.scene.ops.push(match &gradient {
                Some(fill) => SceneOp::GradientStroke {
                    path: band_path,
                    fill: fill.clone(),
                    width_pt: band_width,
                    dash: dash.clone(),
                    cap,
                    join,
                },
                None => SceneOp::StrokePath {
                    path: band_path,
                    color,
                    width_pt: band_width,
                    dash: dash.clone(),
                    cap,
                    join,
                },
            });
        }
        for (open, p) in ends {
            if open {
                self.stroke(p, color, width_pt)
            } else if !p.is_empty() {
                self.solid(p, color)
            }
        }
    }

    /// The fill a shape draws: its own, its layout placeholder's, then `p:style`'s.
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

    /// The shape's line, with what it leaves out taken from `a:lnRef`.
    fn style_line(
        &self,
        own: Option<&LineSpec>,
        ph: Option<&PlaceholderProps>,
        style: Option<&ShapeStyleRef>,
    ) -> Option<LineSpec> {
        let own = own.or(ph.and_then(|p| p.line.as_ref()));
        let theme = match style.and_then(|s| {
            self.inherit
                .theme
                .resolve_style_matrix(StyleMatrix::Line, &s.ln_ref)
        }) {
            Some(ThemeStyle::Line(l)) => Some(l),
            _ => None,
        };
        match (own, theme) {
            (Some(own), Some(theme)) => {
                let mut l = own.clone();
                if l.fill == FillSpec::Inherit {
                    l.fill = theme.fill
                }
                l.width_emu = l.width_emu.or(theme.width_emu);
                l.dash = l.dash.or(theme.dash);
                l.cap = l.cap.or(theme.cap);
                l.join = l.join.or(theme.join);
                Some(l)
            }
            (own, theme) => own.cloned().or(theme),
        }
    }

    fn style_effects(
        &self,
        own: &EffectSpec,
        ph: Option<&PlaceholderProps>,
        style: Option<&ShapeStyleRef>,
    ) -> EffectSpec {
        if *own != EffectSpec::default() {
            return own.clone();
        }
        if let Some(e) = ph.and_then(|p| p.effects.clone()) {
            return e;
        }
        match style.and_then(|s| {
            self.inherit
                .theme
                .resolve_style_matrix(StyleMatrix::Effect, &s.effect_ref)
        }) {
            Some(ThemeStyle::Effect(e)) => e,
            _ => EffectSpec::default(),
        }
    }

    /// `a:fontRef`: the default text color and theme font of the shape's text.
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

    fn effects_below(&mut self, path: &[PathCmd], e: &EffectSpec) {
        if let Some(s) = &e.outer_shadow {
            if let Some(color) = self.color(&s.color) {
                let (sin, cos) = (s.direction_60k as f32 / 60000.).to_radians().sin_cos();
                let d = pt(s.distance_emu);
                self.scene.ops.push(SceneOp::EffectLayer {
                    path: path.to_vec(),
                    effect: SceneEffect::OuterShadow {
                        color,
                        blur_pt: pt(s.blur_emu),
                        offset: [d * cos, d * sin],
                    },
                });
            }
        }
        if let Some(g) = &e.glow {
            if let Some(color) = self.color(&g.color) {
                self.scene.ops.push(SceneOp::EffectLayer {
                    path: path.to_vec(),
                    effect: SceneEffect::Glow {
                        color,
                        radius_pt: pt(g.radius_emu),
                    },
                });
            }
        }
    }

    fn effects_inner(&mut self, path: &[PathCmd], e: &EffectSpec) {
        if let Some(s) = &e.inner_shadow {
            if let Some(color) = self.color(&s.color) {
                let (sin, cos) = (s.direction_60k as f32 / 60000.).to_radians().sin_cos();
                let d = pt(s.distance_emu);
                self.scene.ops.push(SceneOp::EffectLayer {
                    path: path.to_vec(),
                    effect: SceneEffect::InnerShadow {
                        color,
                        blur_pt: pt(s.blur_emu),
                        offset: [d * cos, d * sin],
                    },
                });
            }
        }
    }

    fn reflection_effect(r: &ReflectionSpec) -> Reflection {
        let (sin, cos) = (r.direction_60k as f32 / 60000.).to_radians().sin_cos();
        let d = pt(r.distance_emu);
        Reflection {
            blur_pt: pt(r.blur_emu),
            offset: [d * cos, d * sin],
            start_alpha: r.start_alpha.map_or(1., |v| v as f32 / 100000.),
            end_alpha: r.end_alpha.map_or(0., |v| v as f32 / 100000.),
            end_pos: r.end_pos.map_or(1., |v| v as f32 / 100000.),
        }
    }

    fn picture_effects(&self, e: &PictureEffects) -> ImageEffects {
        let pct = |v: Option<i32>| v.map_or(0., |v| v as f32 / 100000.);
        ImageEffects {
            grayscale: e.grayscale,
            bright: pct(e.lum_bright),
            contrast: pct(e.lum_contrast),
            duotone: e
                .duotone
                .as_ref()
                .and_then(|(a, b)| Some([self.color(a)?, self.color(b)?])),
            tile: e.tile.as_ref().map(|t| ImageTile {
                offset_pt: [pt(t.tx_emu), pt(t.ty_emu)],
                scale: [t.sx as f32 / 100000., t.sy as f32 / 100000.],
            }),
        }
    }

    /// A play or speaker badge on an audio or video poster.
    fn media_badge(&mut self, kind: &MediaKind, [_, _, w, h]: [f32; 4]) {
        let s = (w.min(h) * 0.2).clamp(8., 28.);
        let m = (w.min(h) * 0.04).min(6.);
        let (x, y) = (m, h - s - m);
        self.solid(
            geom::ellipse(x + s / 2., y + s / 2., s / 2., s / 2.),
            [20, 24, 32, 170],
        );
        let p = |u: f32, v: f32| (x + u * s, y + v * s);
        let icon = match kind {
            MediaKind::Video => geom::polygon(&[p(0.4, 0.3), p(0.72, 0.5), p(0.4, 0.7)]),
            MediaKind::Audio => geom::polygon(&[
                p(0.28, 0.42),
                p(0.4, 0.42),
                p(0.6, 0.27),
                p(0.6, 0.73),
                p(0.4, 0.58),
                p(0.28, 0.58),
            ]),
        };
        self.solid(icon, [255; 4]);
    }

    /// A shape of the slide's own tree, with its ops and missing glyphs kept apart.
    fn top_shape(&mut self, node: &ShapeNode, owner: &str) {
        let start = self.scene.ops.len();
        let others = std::mem::take(&mut self.scene.missing_glyphs);
        self.shape(node, Affine2D::identity(), owner);
        let own = std::mem::replace(&mut self.scene.missing_glyphs, others);
        self.scene.shape_glyphs.push((node.id, own));
        let ops = start..self.scene.ops.len();
        self.scene.shape_op_ranges.insert(node.id, ops);
    }

    /// Draw a shape, and note which ops are its own if it can be hit.
    fn shape(&mut self, node: &ShapeNode, parent: Affine2D, owner: &str) {
        let (hit, start) = (self.scene.hit_bounds.len(), self.scene.ops.len());
        self.draw_shape(node, parent, owner);
        let end = self.scene.ops.len();
        if let Some(hit) = self.scene.hit_bounds.get_mut(hit) {
            hit.ops = start..end;
        }
    }

    fn draw_shape(&mut self, node: &ShapeNode, parent: Affine2D, owner: &str) {
        let x = node
            .raw_xfrm
            .or(node.effective_xfrm)
            .or_else(|| {
                if owner != self.inherit.part_path {
                    return None;
                }
                self.inherit
                    .placeholders
                    .iter()
                    .find(|p| p.shape_id == node.id)?
                    .effective_xfrm
            })
            .unwrap_or_default();
        let (w, h) = (pt(x.ext_cx), pt(x.ext_cy));
        let r = [0., 0., w, h];
        let local = Affine2D::from_shape_xfrm(&x);
        let transform = matrix(local.then(&parent));
        let id = node.id;
        if owner == self.inherit.part_path && self.scene.hidden_shapes.contains(&id) {
            return;
        }
        let own = !self.is_master_decor;
        if own {
            if let Some(target) = self.clicks.remove(&id) {
                self.scene.links.push(LinkRegion {
                    rect_pt: r,
                    transform,
                    target,
                });
            }
            self.scene.hit_bounds.push(ShapeHitBounds {
                shape_id: id,
                local_rect_pt: r,
                transform,
                z_index: self.scene.hit_bounds.len(),
                is_text: matches!(node.kind, ShapeKind::Shape { text: Some(_), .. }),
                is_group: matches!(node.kind, ShapeKind::Group { .. }),
                ops: 0..0,
            });
        }
        if let ShapeKind::Group {
            children,
            child_frame,
        } = &node.kind
        {
            let group = if node.raw_xfrm.is_some() {
                compose_group_affine(&Affine2D::identity(), &x, child_frame)
            } else {
                local
            };
            self.scene.ops.push(SceneOp::PushTransform(matrix(group)));
            for child in children {
                self.shape(child, group.then(&parent), owner);
            }
            self.scene.ops.push(SceneOp::PopTransform);
            return;
        }
        self.scene.ops.push(SceneOp::PushTransform(matrix(local)));
        let inherit = self.inherit;
        let ph = inherit
            .placeholder_props
            .iter()
            .find(|p| own && owner == inherit.part_path && p.shape_id == id);
        let style = node.style.as_ref().or(ph.and_then(|p| p.style.as_ref()));
        match &node.kind {
            ShapeKind::Shape {
                geom,
                fill,
                line,
                effects,
                text,
            } => {
                let ph_geom = ph
                    .and_then(|p| p.geom.clone())
                    .map(|name| ShapeGeom::Preset {
                        name,
                        av_lst: vec![],
                    });
                let g = geom::shape_geom(geom.as_ref().or(ph_geom.as_ref()), "rect", w, h);
                let fill = self.style_fill(fill, ph, style);
                let resolved_line = self.style_line(line.as_deref(), ph, style);
                let has_fill =
                    !matches!(fill, FillSpec::None | FillSpec::Inherit | FillSpec::Group);
                let has_line = resolved_line
                    .as_ref()
                    .is_some_and(|l| l.fill != FillSpec::None && l.width_emu != Some(0));
                let effects = self.style_effects(effects, ph, style);
                let outline = if has_fill || has_line {
                    g.outline()
                } else {
                    Default::default()
                };
                if has_fill {
                    self.effects_below(&outline, &effects);
                }
                let soft_edge_pt = has_fill
                    .then_some(effects.soft_edge_emu)
                    .flatten()
                    .filter(|&v| v > 0)
                    .map(pt);
                let reflection = (has_fill || has_line)
                    .then(|| effects.reflection.as_ref().map(Self::reflection_effect))
                    .flatten();
                let group_start = (soft_edge_pt.is_some() || reflection.is_some())
                    .then_some(self.scene.ops.len());
                for p in &g.paths {
                    self.fill(p.cmds.clone(), r, &fill, owner, p.fill_mode);
                }
                if has_fill {
                    self.effects_inner(&outline, &effects);
                }
                if let Some(l) = resolved_line {
                    for p in g.paths.iter().filter(|p| p.stroke) {
                        self.line(p.cmds.clone(), &l);
                    }
                }
                if let Some(start) = group_start {
                    let ops: Vec<_> = self.scene.ops.drain(start..).collect();
                    if !ops.is_empty() {
                        self.scene.ops.push(SceneOp::FilteredGroup {
                            rect_pt: r,
                            outline,
                            soft_edge_pt,
                            reflection,
                            ops,
                        });
                    }
                }
                if let Some(body) = text {
                    // Flips mirror the geometry; the text stays readable.
                    let mut text_transform = transform;
                    if x.flip_h || x.flip_v {
                        let upright = Affine2D::from_shape_xfrm(&Transform2D {
                            flip_h: false,
                            flip_v: false,
                            ..x
                        });
                        self.scene.ops.push(SceneOp::PopTransform);
                        self.scene.ops.push(SceneOp::PushTransform(matrix(upright)));
                        text_transform = matrix(upright.then(&parent));
                    }
                    let font = style.and_then(Self::font_style);
                    self.text(
                        id,
                        body,
                        g.text_rect.unwrap_or(r),
                        text_transform,
                        font.as_ref(),
                        false,
                    );
                }
            }
            ShapeKind::Picture {
                part_path,
                svg_part_path,
                crop,
                geom,
                line,
                effects,
                media,
                ..
            } => {
                let clip = geom::shape_geom(geom.as_ref(), "rect", w, h).outline();
                let opacity = effects
                    .alpha_mod_fix
                    .map_or(1., |a| (a as f32 / 100000.).clamp(0., 1.));
                let fx = self.picture_effects(effects);
                let part = svg_part_path.clone().unwrap_or_else(|| part_path.clone());
                self.image(clip.clone(), part, r, *crop, opacity, fx);
                if let Some(m) = media {
                    self.media_badge(&m.kind, r);
                }
                if let Some(l) = line {
                    self.line(clip, l);
                }
            }
            ShapeKind::Connector { geom, line, .. } => {
                let l = self
                    .style_line(line.as_deref(), None, style)
                    .unwrap_or_default();
                for p in geom::shape_geom(geom.as_ref(), "line", w, h).paths {
                    if p.stroke {
                        self.line(p.cmds, &l);
                    }
                }
            }
            ShapeKind::Ink { strokes, .. } => {
                for s in strokes {
                    let Some(&(x0, y0)) = s.points.first() else {
                        continue;
                    };
                    let mut path = vec![PathCmd::MoveTo(pt(x0), pt(y0))];
                    path.extend(s.points.iter().map(|&(x, y)| PathCmd::LineTo(pt(x), pt(y))));
                    let color = s.color.as_ref().and_then(|c| self.color(c));
                    self.scene.ops.push(SceneOp::StrokePath {
                        path,
                        color: color.unwrap_or([0, 0, 0, 255]),
                        width_pt: s.width_emu.map_or(1., pt),
                        dash: None,
                        cap: StrokeCap::Round,
                        join: StrokeJoin::Round,
                    });
                }
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::Table(t)) => {
                self.table(t, id, transform, owner)
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::SmartArt {
                fallback_shapes,
                fallback_drawing,
                ..
            }) if !fallback_shapes.is_empty() => {
                let decor = std::mem::replace(&mut self.is_master_decor, true);
                let part = fallback_drawing.as_deref().unwrap_or(owner);
                for s in fallback_shapes {
                    self.shape(s, local.then(&parent), part);
                }
                self.is_master_decor = decor;
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::Ole(OleNode {
                preview_pic: Some(pic),
                ..
            })) if matches!(pic.kind, ShapeKind::Picture { .. }) => {
                if let ShapeKind::Picture {
                    part_path, crop, ..
                } = &pic.kind
                {
                    self.image(
                        geom::rect(r),
                        part_path.clone(),
                        r,
                        *crop,
                        1.,
                        ImageEffects::default(),
                    );
                }
            }
            ShapeKind::GraphicFrame(frame) => {
                self.scene.ops.push(SceneOp::PushClip(r));
                if let GraphicFrameKind::Chart(c) = frame {
                    self.chart(c, w, h);
                } else {
                    self.solid(geom::rect(r), [237, 241, 246, 255]);
                    let label = match frame {
                        GraphicFrameKind::SmartArt { .. } => "Diagram",
                        GraphicFrameKind::Ole { .. } => "Embedded object",
                        _ => "Object",
                    };
                    self.label(id, label, r, 12., [74, 88, 107, 255]);
                }
                self.scene.ops.push(SceneOp::PopClip);
            }
            ShapeKind::Group { .. } => unreachable!(),
        }
        self.scene.ops.push(SceneOp::PopTransform);
    }

    /// Cell fills, then every border over them, then text. Rows grow to fit their text.
    fn table(&mut self, t: &TableData, id: u32, transform: SceneAffine, owner: &str) {
        let inherit = self.inherit;
        let (rows, cols) = (t.rows.len(), t.cols_emu.len());
        if rows == 0 || cols == 0 {
            return;
        }
        let deck = self.deck;
        let styles = &*self
            .styles
            .get_or_insert_with(|| deck.table_styles().ok().flatten().unwrap_or_default());
        let (cells, background) = {
            let resolve = |r, c| {
                resolve_cell_style_with_theme(
                    styles,
                    Some(&inherit.theme),
                    Some(&inherit.color_map),
                    t,
                    r,
                    c,
                )
            };
            let mut cells: Vec<(usize, usize, &TableCell, CellStyle, TextBody)> = vec![];
            for (i, row) in t.rows.iter().enumerate() {
                for (j, cell) in row.cells.iter().enumerate().take(cols) {
                    if cell.v_merge || cell.h_merge {
                        continue;
                    }
                    let mut style = resolve(i, j);
                    // A merged cell's bottom and right edges are those of its last row and column.
                    let end_r = (i + cell.row_span.max(1) as usize - 1).min(rows - 1);
                    let end_c = (j + cell.grid_span.max(1) as usize - 1).min(cols - 1);
                    for ((r, c), key) in [((end_r, j), "lnB"), ((i, end_c), "lnR")] {
                        if (r, c) != (i, j) {
                            match resolve(r, c).borders.remove(key) {
                                Some(l) => style.borders.insert(key.into(), l),
                                None => style.borders.remove(key),
                            };
                        }
                    }
                    style.borders.extend(cell.borders.clone());
                    let mut body = cell.text.clone();
                    let p = &mut body.props;
                    p.left_inset = cell.mar_l_emu.or(p.left_inset);
                    p.right_inset = cell.mar_r_emu.or(p.right_inset);
                    p.top_inset = cell.mar_t_emu.or(p.top_inset);
                    p.bottom_inset = cell.mar_b_emu.or(p.bottom_inset);
                    p.anchor = cell.anchor.clone().or(p.anchor.clone());
                    cells.push((i, j, cell, style, body));
                }
            }
            let background = resolve_table_background(styles, Some(&inherit.theme), t);
            (cells, background)
        };
        let edges = |sizes: &mut dyn Iterator<Item = f32>| {
            let mut v = vec![0.];
            for s in sizes {
                v.push(v.last().unwrap() + s);
            }
            v
        };
        let xs = edges(&mut t.cols_emu.iter().map(|c| pt(*c)));
        let mut heights: Vec<f32> = t.rows.iter().map(|r| pt(r.height_emu)).collect();
        for (i, j, cell, style, body) in &cells {
            if cell.row_span > 1 {
                continue;
            }
            let w = xs[(j + cell.grid_span.max(1) as usize).min(cols)] - xs[*j];
            let m =
                self.measure_text_box(id, body, [0., 0., w, heights[*i]], Some(&style.text), true);
            if m.height_pt > 0. {
                let insets = pt(body.props.top_inset.unwrap_or(45720))
                    + pt(body.props.bottom_inset.unwrap_or(45720));
                heights[*i] = heights[*i].max(m.height_pt + insets);
            }
        }
        let ys = edges(&mut heights.into_iter());
        let rects: Vec<[f32; 4]> = cells
            .iter()
            .map(|(i, j, cell, ..)| {
                let (x1, y1) = (
                    xs[(j + cell.grid_span.max(1) as usize).min(cols)],
                    ys[(i + cell.row_span.max(1) as usize).min(rows)],
                );
                [xs[*j], ys[*i], x1 - xs[*j], y1 - ys[*i]]
            })
            .collect();
        if let Some(bg) = background {
            let r = [0., 0., xs[cols], ys[rows]];
            self.fill(geom::rect(r), r, &bg, owner, PathFillMode::Norm);
        }
        for ((i, j, _, style, _), &r) in cells.iter().zip(&rects) {
            if !self.is_master_decor {
                self.scene.table_cells.push(TableCellHit {
                    shape_id: id,
                    row: *i,
                    col: *j,
                    rect_pt: r,
                    transform,
                });
            }
            self.fill(geom::rect(r), r, &style.fill, owner, PathFillMode::Norm);
        }
        for ((_, _, cell, style, _), &[x, y, w, h]) in cells.iter().zip(&rects) {
            for (key, a, b, c, d) in [
                ("lnL", x, y, x, y + h),
                ("lnR", x + w, y, x + w, y + h),
                ("lnT", x, y, x + w, y),
                ("lnB", x, y + h, x + w, y + h),
            ] {
                if let Some(l) = style.borders.get(key) {
                    self.line(vec![PathCmd::MoveTo(a, b), PathCmd::LineTo(c, d)], l);
                }
            }
            for (l, from, to) in [
                (&cell.diag_tl_br, (x, y), (x + w, y + h)),
                (&cell.diag_bl_tr, (x, y + h), (x + w, y)),
            ] {
                if let Some(l) = l {
                    self.line(
                        vec![PathCmd::MoveTo(from.0, from.1), PathCmd::LineTo(to.0, to.1)],
                        l,
                    );
                }
            }
        }
        for ((_, _, _, style, body), &r) in cells.iter().zip(&rects) {
            self.text(id, body, r, transform, Some(&style.text), true);
        }
    }
}

fn shade([r, g, b, a]: Color, mode: PathFillMode) -> Color {
    let (target, k) = match mode {
        PathFillMode::Lighten => (255., 0.4),
        PathFillMode::LightenLess => (255., 0.2),
        PathFillMode::Darken => (0., 0.4),
        PathFillMode::DarkenLess => (0., 0.2),
        PathFillMode::None | PathFillMode::Norm => return [r, g, b, a],
    };
    let mix = |v: u8| (v as f32 + (target - v as f32) * k).round() as u8;
    [mix(r), mix(g), mix(b), a]
}

fn resolve_part(source: &str, target: &str) -> String {
    let mut parts = if target.starts_with('/') {
        vec![]
    } else {
        source.split('/').collect::<Vec<_>>()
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

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A blank deck with `content` added to slide 256, after `configure` stages more.
    pub(crate) fn deck(content: &str, configure: impl FnOnce(&mut WorkingParts<'_>)) -> PptxDeck {
        const SLIDE: &str = "ppt/slides/slide1.xml";
        let blank = PptxDeck::blank().unwrap();
        let mut parts = WorkingParts::new(blank.package());
        let xml = parts.read_utf8(SLIDE).unwrap();
        parts.stage(
            SLIDE,
            xml.replace("</p:spTree>", &format!("{content}</p:spTree>")),
        );
        configure(&mut parts);
        let patch = parts.into_patch_and_replay(false).unwrap().0;
        let bytes = blank.package().save_patched_to_bytes(&patch).unwrap();
        PptxDeck::from_bytes(bytes, Default::default()).unwrap()
    }

    /// A filled 144 x 36 pt text box at `x` EMU, with `more` after its fill.
    pub(crate) fn sp(id: u32, x: i64, more: &str, body_pr: &str, text: &str) -> String {
        format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="Shape {id}"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="{x}" y="457200"/><a:ext cx="1828800" cy="457200"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:solidFill><a:srgbClr val="DDEEFF"/></a:solidFill>{more}</p:spPr><p:txBody>{body_pr}<a:lstStyle/><a:p><a:r><a:rPr lang="en-US" sz="1800"/><a:t>{text}</a:t></a:r></a:p></p:txBody></p:sp>"#
        )
    }

    fn snapshot(s: &SlideScene) -> String {
        let mut ranges: Vec<_> = s.shape_op_ranges.iter().collect();
        ranges.sort_by_key(|r| *r.0);
        let hits = (&s.hit_bounds, &s.links, &s.overflows, &s.table_cells);
        format!("{:?}", (&s.ops, hits, &s.placeholder_guides, ranges))
    }

    #[test]
    fn rebuilt_shape_matches_a_full_build() {
        let mut fonts = FontSystem::new();
        let long = "Text that wraps onto more lines than its box holds. ".repeat(4);
        let line = r#"<a:ln w="12700"><a:solidFill><a:srgbClr val="000000"/></a:solidFill></a:ln>"#;
        let slide = |first: String| {
            let second = sp(3, 4572000, "", "<a:bodyPr/>", &long);
            deck(&(first + &second), |_| {})
        };
        let before = slide(sp(2, 457200, "", "<a:bodyPr/>", "Short"));
        // The first shape gains an outline and overflowing text, so the second's ops move.
        let after = slide(sp(2, 457200, line, "<a:bodyPr/>", &long));
        let mut scene = SlideScene::build(&before, 256, &mut fonts).unwrap();
        let moved = scene.shape_op_ranges[&3].clone();
        let (shapes, inherit) = after.shapes_with_inheritance(256).unwrap();
        let first = shapes.iter().find(|s| s.id == 2).unwrap();
        assert!(scene
            .rebuild_shape(&after, &mut fonts, &inherit, first)
            .unwrap());
        let full = SlideScene::build(&after, 256, &mut fonts).unwrap();
        assert_eq!(snapshot(&scene), snapshot(&full));
        assert!(full.shape_op_ranges[&3].start > moved.start);
        assert!(fonts.db().is_empty() || full.overflows.len() == 2);
    }

    #[test]
    fn rebuilt_shapes_replace_their_missing_glyphs() {
        let mut fonts = FontSystem::new();
        let slide = |first: &str| {
            let first = sp(2, 457200, "", "<a:bodyPr/>", first);
            let second = sp(3, 4572000, "", "<a:bodyPr/>", "\u{380}");
            deck(&(first + &second), |_| {})
        };
        let mut scene = SlideScene::build(&slide("\u{378}\u{379}"), 256, &mut fonts).unwrap();
        let mut edit = |text: &str| {
            let d = slide(text);
            let (shapes, inherit) = d.shapes_with_inheritance(256).unwrap();
            let first = shapes.iter().find(|s| s.id == 2).unwrap();
            assert!(scene
                .rebuild_shape(&d, &mut fonts, &inherit, first)
                .unwrap());
            let w = scene.missing_glyphs.warnings().remove(0);
            (w.count, w.sample_chars)
        };
        for _ in 0..3 {
            assert_eq!(edit("\u{378}\u{379}"), (3, "\u{378}\u{379}\u{380}".into()));
        }
        assert_eq!(edit("\u{378}"), (2, "\u{378}\u{380}".into()));
        assert_eq!(edit("fixed"), (1, "\u{380}".into()));
    }

    #[test]
    fn rebuild_declines_what_needs_a_full_build() {
        let mut fonts = FontSystem::new();
        let grows = sp(2, 0, "", "<a:bodyPr><a:spAutoFit/></a:bodyPr>", "Grows");
        let table = r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="5" name="Table"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr><p:xfrm><a:off x="0" y="0"/><a:ext cx="914400" cy="457200"/></p:xfrm><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table"><a:tbl><a:tblPr/><a:tblGrid><a:gridCol w="914400"/></a:tblGrid><a:tr h="457200"><a:tc><a:txBody><a:bodyPr/><a:p><a:r><a:t>Cell</a:t></a:r></a:p></a:txBody><a:tcPr/></a:tc></a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame>"#;
        let group = format!(
            r#"<p:grpSp><p:nvGrpSpPr><p:cNvPr id="6" name="Group"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="1828800" cy="457200"/><a:chOff x="0" y="0"/><a:chExt cx="1828800" cy="457200"/></a:xfrm></p:grpSpPr>{}</p:grpSp>"#,
            sp(7, 0, "", "<a:bodyPr/>", "Child")
        );
        let connector = r#"<p:cxnSp><p:nvCxnSpPr><p:cNvPr id="8" name="Connector"/><p:cNvCxnSpPr/><p:nvPr/></p:nvCxnSpPr><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="914400" cy="0"/></a:xfrm><a:prstGeom prst="line"><a:avLst/></a:prstGeom><a:ln w="12700"><a:solidFill><a:srgbClr val="000000"/></a:solidFill></a:ln></p:spPr></p:cxnSp>"#;
        let plain = sp(4, 0, "", "<a:bodyPr/>", "Plain");
        let d = deck(&[&grows, table, &group, connector, &plain].concat(), |_| {});
        let mut scene = SlideScene::build(&d, 256, &mut fonts).unwrap();
        let (shapes, inherit) = d.shapes_with_inheritance(256).unwrap();
        let by_id = |id| shapes.iter().find(|s| s.id == id).unwrap();
        let mut unnamed = by_id(4).clone();
        unnamed.id = 0;
        let child = match &by_id(6).kind {
            ShapeKind::Group { children, .. } => children[0].clone(),
            _ => panic!("group"),
        };
        let before = snapshot(&scene);
        for s in [by_id(2), by_id(5), by_id(6), by_id(8), &unnamed, &child] {
            let rebuilt = scene.rebuild_shape(&d, &mut fonts, &inherit, s).unwrap();
            assert!(!rebuilt, "shape {} {:?}", s.id, s.name);
        }
        assert_eq!(snapshot(&scene), before);
        assert!(scene
            .rebuild_shape(&d, &mut fonts, &inherit, by_id(4))
            .unwrap());
        assert_eq!(snapshot(&scene), before);
        // A list style override anywhere on the slide needs the full build.
        let listed = plain.replace(
            "<a:lstStyle/>",
            r#"<a:lstStyle><a:lvl1pPr marL="0"/></a:lstStyle>"#,
        );
        let d = deck(&listed, |_| {});
        let mut scene = SlideScene::build(&d, 256, &mut fonts).unwrap();
        let (shapes, inherit) = d.shapes_with_inheritance(256).unwrap();
        let s = shapes.iter().find(|s| s.id == 4).unwrap();
        assert!(!scene.rebuild_shape(&d, &mut fonts, &inherit, s).unwrap());
    }

    #[test]
    fn hidden_shapes_draw_nothing_and_take_no_hits() {
        let mut fonts = FontSystem::new();
        let hidden = sp(2, 0, "", "<a:bodyPr/>", "Hidden")
            .replace(r#"name="Shape 2""#, r#"name="Shape 2" hidden="1""#);
        let d = deck(
            &(hidden + &sp(3, 4572000, "", "<a:bodyPr/>", "Shown")),
            |_| {},
        );
        let scene = SlideScene::build(&d, 256, &mut fonts).unwrap();
        assert_eq!(scene.hidden_shapes, BTreeSet::from([2]));
        assert_eq!(
            hidden_shape_ids(&d, "ppt/slides/slide1.xml"),
            scene.hidden_shapes
        );
        assert!(scene.shape_op_ranges[&2].is_empty());
        assert!(!scene.shape_op_ranges[&3].is_empty());
        assert!(scene.hit_bounds.iter().all(|h| h.shape_id != 2));
        assert!(scene.hit_bounds.iter().any(|h| h.shape_id == 3));
    }

    #[test]
    fn master_and_layout_parts_build_with_their_placeholders() {
        let mut fonts = FontSystem::new();
        let d = PptxDeck::blank().unwrap();
        let layout = &d.layouts()[0];
        for part in [&layout.master_part, &layout.part_path] {
            let scene = SlideScene::build_part_no_fonts(&d, part, &mut fonts).unwrap();
            let (shapes, _) = read_part_shapes(&d, part).unwrap();
            assert!(!scene.placeholder_guides.is_empty(), "{part}");
            assert!(scene.width_pt > 0. && !scene.ops.is_empty(), "{part}");
            for s in &shapes {
                assert!(scene.shape_op_ranges.contains_key(&s.id), "{part} {}", s.id);
            }
        }
    }
}
