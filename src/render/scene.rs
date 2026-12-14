//! Display list in points (top left origin, Y down). Rectangles are [x, y, width, height].
use super::geom_paths::{self as geom, PathCmd};
use bitefoundry_pptx::{
    shapes::{compose_group_affine, Affine2D},
    tables::{resolve_cell_style, TableStyleSet},
    *,
};
use cosmic_text::{fontdb, FontSystem, LayoutGlyph};
use std::{collections::HashMap, ops::Range};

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
    StrokePath {
        path: Vec<PathCmd>,
        color: Color,
        width_pt: f32,
        dash: Option<Vec<f32>>,
        cap: StrokeCap,
        join: StrokeJoin,
    },
    DrawImage {
        media_part: String,
        rect_pt: [f32; 4],
        src_crop: Option<CropRect>,
        opacity: f32,
    },
    DrawText {
        shape_id: u32,
        box_pt: [f32; 4],
        runs: Vec<ShapedTextRun>,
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
        Self::from_parts(
            deck,
            slide_id,
            fonts,
            &deck.slide_resolved(slide_id)?.slide,
            &deck.shapes(slide_id)?,
        )
    }

    pub(crate) fn from_parts(
        deck: &PptxDeck,
        slide_id: u32,
        fonts: &mut FontSystem,
        inherit: &Inheritance,
        shapes: &[ShapeNode],
    ) -> Result<Self> {
        let size = &deck.summary().slide_size;
        let parts = WorkingParts::new(deck.package());
        let xml = parts.read_utf8(&inherit.part_path)?;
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
            styles: deck.table_styles()?.unwrap_or_default(),
            lists: HashMap::new(),
            clicks: HashMap::new(),
        };
        b.background();
        for decoration in deck.master_layout_shapes(slide_id)? {
            b.shape(
                &decoration.shape,
                Affine2D::identity(),
                &decoration.owner_part,
            );
        }
        // Shape IDs are local to a part. Keep only drawing ops from decorations.
        b.scene.hit_bounds.clear();
        b.scene.links.clear();
        b.scene.table_cells.clear();
        b.scene.overflows.clear();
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
        if xml.contains("hlinkClick") || xml.contains("lstStyle") {
            let root = xml_util::parse(&xml)?;
            let rels = parts.read_rels(&inherit.part_path)?;
            let mut nodes = vec![&root];
            while let Some(el) = nodes.pop() {
                nodes.extend(&el.children);
                let Some(nv) = el.children.iter().find_map(|c| c.p("cNvPr")) else {
                    continue;
                };
                let Some(id) = nv.num("id") else { continue };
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
            b.shape(shape, Affine2D::identity(), &inherit.part_path);
        }
        Ok(b.scene)
    }
}

pub(super) struct Builder<'a> {
    pub scene: SlideScene,
    pub fonts: &'a mut FontSystem,
    pub inherit: &'a Inheritance,
    deck: &'a PptxDeck,
    styles: TableStyleSet,
    pub lists: HashMap<u32, TextStyleCascade>,
    clicks: HashMap<u32, HyperlinkAction>,
}

impl Builder<'_> {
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
    fn background(&mut self) {
        let r = [0., 0., self.scene.width_pt, self.scene.height_pt];
        let Some(bg) = &self.inherit.background else {
            self.solid(geom::rect(r), [255; 4]);
            return;
        };
        if let Some(c) = bg.effective_color {
            self.solid(geom::rect(r), rgba(c));
            return;
        }
        self.solid(geom::rect(r), [255; 4]);
        let theme_fill = bg.style_index.and_then(|i| {
            let (key, idx) = match i {
                1..=999 => ("fillStyleLst", i - 1),
                1001.. => ("bgFillStyleLst", i - 1001),
                _ => return None,
            };
            self.inherit.theme.formats.get(key)?.get(idx as usize)
        });
        if let Some(root) = geom::fragment(theme_fill.unwrap_or(&bg.xml)) {
            let pr = root.p("bg").and_then(|b| b.p("bgPr")).unwrap_or(&root);
            let part = if theme_fill.is_some() {
                self.inherit.theme_part.as_ref().unwrap_or(&bg.part_path)
            } else {
                &bg.part_path
            };
            let ph = bg
                .color
                .as_ref()
                .and_then(|c| self.inherit.theme.resolve(c, &self.inherit.color_map, None));
            self.fill(geom::rect(r), r, &text::parse_fill(pr), part, ph);
        }
    }

    fn fill(
        &mut self,
        path: Vec<PathCmd>,
        rect_pt: [f32; 4],
        spec: &FillSpec,
        source: &str,
        ph: Option<RgbaColor>,
    ) {
        let [x, y, w, h] = rect_pt;
        let fill = match spec {
            FillSpec::Gradient {
                stops,
                angle_60k,
                path,
            } => {
                let mut stops: Vec<_> = stops
                    .iter()
                    .filter_map(|(pos, c)| {
                        Some((
                            (*pos as f32 / 100000.).clamp(0., 1.),
                            rgba(self.inherit.theme.resolve(c, &self.inherit.color_map, ph)?),
                        ))
                    })
                    .collect();
                stops.sort_by(|a, b| a.0.total_cmp(&b.0));
                let (cx, cy) = (x + w / 2., y + h / 2.);
                if path.is_some() {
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
                }
            }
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
                self.image(path, media_part, rect_pt, *crop);
                return;
            }
            _ => {
                if let Some(c) = self.ink(spec) {
                    SceneFill::Solid(c)
                } else {
                    return;
                }
            }
        };
        self.scene.ops.push(SceneOp::FillPath {
            path,
            fill,
            even_odd: false,
        });
    }

    fn image(
        &mut self,
        path: Vec<PathCmd>,
        media_part: String,
        rect_pt: [f32; 4],
        src_crop: Option<CropRect>,
    ) {
        let clip = !path.is_empty() && path != geom::rect(rect_pt);
        if clip {
            self.scene.ops.push(SceneOp::PushClipPath(path));
        }
        self.scene.ops.push(SceneOp::DrawImage {
            media_part,
            rect_pt,
            src_crop,
            opacity: 1.,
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
        let cap = match line.cap.as_deref() {
            Some("rnd") => StrokeCap::Round,
            Some("sq") => StrokeCap::Square,
            _ => StrokeCap::Butt,
        };
        let dash = match line.dash.as_deref() {
            Some("dot" | "sysDot") => Some(vec![1., 2.]),
            Some("dash" | "sysDash") => Some(vec![4., 3.]),
            Some("lgDash") => Some(vec![8., 3.]),
            Some("dashDot" | "lgDashDot" | "sysDashDot") => Some(vec![4., 2., 1., 2.]),
            _ => None,
        }
        .map(|v| v.into_iter().map(|x| x * width_pt).collect());
        let mut ends = vec![];
        if line.head.is_some() || line.tail.is_some() {
            let mut points = vec![];
            for &cmd in &path {
                use PathCmd::*;
                match cmd {
                    MoveTo(x, y) | LineTo(x, y) => points.push((x, y)),
                    QuadTo(a, b, x, y) => points.extend([(a, b), (x, y)]),
                    CubicTo(a, b, c, d, x, y) => points.extend([(a, b), (c, d), (x, y)]),
                    Close => {}
                }
            }
            points.dedup();
            let n = points.len();
            if n >= 2 {
                for (end, i, j) in [(&line.head, 0, 1), (&line.tail, n - 1, n - 2)] {
                    if let Some(spec) = end {
                        ends.push((
                            spec.kind == "arrow",
                            geom::arrowhead(spec, points[i], points[j], width_pt),
                        ));
                    }
                }
            }
        }
        self.scene.ops.push(SceneOp::StrokePath {
            path,
            color,
            width_pt,
            dash,
            cap,
            join: StrokeJoin::Miter,
        });
        for (open, p) in ends {
            if open {
                self.stroke(p, color, width_pt)
            } else if !p.is_empty() {
                self.solid(p, color)
            }
        }
    }

    fn shape(&mut self, node: &ShapeNode, parent: Affine2D, owner: &str) {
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
        });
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
        let path = |g: &Option<ShapeGeom>, default: &str| match g {
            Some(ShapeGeom::Custom { paths }) => geom::custom_geom_paths(paths, w, h),
            Some(ShapeGeom::Preset { name, av_lst }) => geom::preset_geom_path(name, av_lst, w, h),
            None => geom::preset_geom_path(default, &[], w, h),
        };
        match &node.kind {
            ShapeKind::Shape {
                geom,
                fill,
                line,
                text,
                ..
            } => {
                let p = path(geom, "rect");
                self.fill(p.clone(), r, fill, owner, None);
                if let Some(l) = line {
                    self.line(p, l);
                }
                if let Some(body) = text {
                    self.text(id, body, r, transform, None);
                }
            }
            ShapeKind::Picture {
                part_path,
                svg_part_path,
                crop,
                geom,
                line,
                ..
            } => {
                let media_part = if part_path.is_empty() {
                    svg_part_path.clone().unwrap_or_default()
                } else {
                    part_path.clone()
                };
                self.image(path(geom, "rect"), media_part, r, *crop);
                if let Some(l) = line {
                    self.line(path(geom, "rect"), l);
                }
            }
            ShapeKind::Connector { geom, line, .. } => self.line(
                path(geom, "line"),
                line.as_deref().unwrap_or(&LineSpec::default()),
            ),
            ShapeKind::GraphicFrame(GraphicFrameKind::Table(t)) => {
                self.table(t, id, transform, owner)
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

    fn table(&mut self, t: &TableData, id: u32, transform: SceneAffine, owner: &str) {
        let mut y = 0.;
        for (i, row) in t.rows.iter().enumerate() {
            let mut x = 0.;
            for (j, (cell, &col)) in row.cells.iter().zip(&t.cols_emu).enumerate() {
                if !cell.v_merge && !cell.h_merge {
                    let w = t.cols_emu[j..]
                        .iter()
                        .take(cell.grid_span.max(1) as usize)
                        .map(|v| pt(*v))
                        .sum();
                    let h = t.rows[i..]
                        .iter()
                        .take(cell.row_span.max(1) as usize)
                        .map(|r| pt(r.height_emu))
                        .sum();
                    let r = [x, y, w, h];
                    self.scene.table_cells.push(TableCellHit {
                        shape_id: id,
                        row: i,
                        col: j,
                        rect_pt: r,
                        transform,
                    });
                    let style = resolve_cell_style(&self.styles, t, i, j);
                    self.fill(geom::rect(r), r, &style.fill, owner, None);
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
                    self.text(id, &cell.text, r, transform, Some(&style.text));
                }
                x += pt(col);
            }
            y += pt(row.height_emu);
        }
    }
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
