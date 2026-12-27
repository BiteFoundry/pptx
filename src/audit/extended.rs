//! Checks reported apart from `findings`, whose names and counts clients rely on: broken
//! relationships of the package, and geometry that hides, stretches or is ignored.
use super::SlideAudit;
use crate::render::{
    crop_box, decode,
    geom_paths::{shape_geom, to_tiny_skia_path},
    presets_187::adjust_limits,
    render_scene_to_surface, svg_tree, vector_media, MediaCache, PathCmd, SceneAffine, SceneOp,
    SlideScene,
};
use bitefoundry_pixel_ui::PixelSurface;
use bitefoundry_pptx::{
    media::EMU_PER_PT, shapes::Affine2D, CropRect, FillSpec, OpcPackage, PictureEffects, PptxDeck,
    ShapeGeom,
};
use cosmic_text::{FontSystem, SwashCache};
use serde::Serialize;
use tiny_skia::{FillRule, Mask, Path, Pixmap, Rect, Transform};

/// A relationship that leads nowhere, by package part: slides may not even open.
#[derive(Serialize, Debug, Default)]
pub struct PackageFinding {
    pub check: &'static str,
    pub severity: &'static str,
    /// `duplicate_rel_id`, `missing_target_part`, `undeclared_rel_ref` or `unreadable_part`.
    pub kind: &'static str,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source_part: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub rels_part: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub rel_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribute: Option<String>,
    pub message: String,
}

/// Broken relationships and references, read from the package without opening its slides.
pub(crate) fn package_findings(package: &OpcPackage) -> Vec<PackageFinding> {
    let finding = |kind, message| PackageFinding {
        check: "broken_part_ref",
        severity: "warning",
        kind,
        message,
        ..Default::default()
    };
    match package.audit_relationships() {
        Err(e) => vec![finding("unreadable_part", e.to_string())],
        Ok(issues) => (issues.into_iter())
            .map(|i| PackageFinding {
                source_part: i.source_part.clone(),
                rels_part: i.rels_part.clone(),
                rel_id: i.rel_id.clone(),
                target: i.target.clone(),
                attribute: i.attribute.clone(),
                ..finding(i.kind.as_str(), i.to_string())
            })
            .collect(),
    }
}

/// A shape size in EMU, as `a:ext` holds it.
#[derive(Serialize, Debug, Clone, Copy, PartialEq)]
pub struct Extent {
    pub width: i64,
    pub height: i64,
}

#[derive(Serialize, Debug)]
pub struct ExtendedFinding {
    pub slide_id: u32,
    pub slide_index: usize,
    pub shape_id: u32,
    pub check: &'static str,
    pub severity: &'static str,
    pub message: String,
    /// The shapes over a hidden one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub covered_by: Vec<u32>,
    /// The undistorted size that fits the picture's frame.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended: Option<Extent>,
}

/// What the checks need of an image part the renderer can draw.
pub(super) struct ImageInfo {
    size: Option<[f32; 2]>,
}

pub(super) fn image_info(deck: &PptxDeck, part: &str) -> Option<ImageInfo> {
    if let Some(svg) = vector_media(deck, part) {
        let size =
            svg_tree(&svg, Default::default()).map(|t| [t.size().width(), t.size().height()]);
        return Some(ImageInfo { size });
    }
    let image = decode(&deck.package().read_part(part).ok()?)?;
    Some(ImageInfo {
        size: Some([image.width() as f32, image.height() as f32]),
    })
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Content {
    /// Text, on a panel when the shape is filled.
    Text {
        filled: bool,
    },
    Picture,
    /// A chart or table, which may outgrow its frame.
    Frame,
}

/// A drawn shape, in drawing order.
pub(super) struct Drawn {
    id: u32,
    /// Its outline in slide points.
    path: Option<Path>,
    content: Content,
}

/// Samples along the longer side of the area a check looks at.
const SAMPLES: f32 = 100.;
/// Hidden share from which a shape is reported, less what sampling may miss.
const MIN_HIDDEN: f32 = 0.2 - 0.002;

fn transformed(path: &[PathCmd], m: SceneAffine) -> Option<Path> {
    to_tiny_skia_path(path)?.transform(affine(m))
}

fn affine([a, b, c, d, tx, ty]: SceneAffine) -> Transform {
    Transform::from_row(a, b, c, d, tx, ty)
}

/// What each shape of the slide draws apart from text and shadows, in slide points and drawing
/// order.
fn layers(scene: &SlideScene) -> Vec<(u32, Vec<SceneOp>)> {
    let own = scene.shape_op_ranges.values().map(|r| r.start).min();
    let mut ops = scene.ops[own.unwrap_or(scene.ops.len())..].iter();
    let mut groups = vec![];
    let mut layers = vec![];
    // Every shape with hit bounds opens one transform; that of a group closes after its children.
    for hit in &scene.hit_bounds {
        let local = loop {
            match ops.next() {
                Some(SceneOp::PushTransform(m)) => break affine(*m),
                Some(SceneOp::PopTransform) => drop(groups.pop()),
                Some(_) => {}
                None => return layers,
            }
        };
        let group: Transform = groups.last().copied().unwrap_or_default();
        let m = group.pre_concat(local);
        if hit.is_group {
            groups.push(m);
            continue;
        }
        let mut layer = vec![SceneOp::PushTransform([m.sx, m.ky, m.kx, m.sy, m.tx, m.ty])];
        let mut depth = 1;
        while depth > 0 {
            let Some(op) = ops.next() else { break };
            match op {
                SceneOp::PushTransform(_) => depth += 1,
                SceneOp::PopTransform => depth -= 1,
                _ => {}
            }
            if !matches!(op, SceneOp::DrawText { .. } | SceneOp::EffectLayer { .. }) {
                layer.push(op.clone());
            }
        }
        layers.push((hit.shape_id, layer));
    }
    layers
}

/// Draws layers to see how opaque they are.
struct Painter<'a> {
    deck: &'a PptxDeck,
    fonts: &'a mut FontSystem,
    media: &'a mut MediaCache,
    swash: SwashCache,
}

impl Painter<'_> {
    /// The share of `area` hidden by `over`, and the shapes that hide some of it.
    fn hidden(&mut self, area: &Path, over: &[(u32, &[SceneOp])]) -> (f32, Vec<u32>) {
        let b = area.bounds();
        let scale = SAMPLES / b.width().max(b.height()).max(0.01);
        let [w, h] = [b.width(), b.height()].map(|v| (v * scale).ceil().max(1.) as u32);
        let to_grid = Transform::from_translate(-b.x(), -b.y()).post_scale(scale, scale);
        let Some(mut seen) = Mask::new(w, h).filter(|_| !over.is_empty()) else {
            return (0., vec![]);
        };
        seen.fill_path(area, FillRule::Winding, true, to_grid);
        let mut left: Vec<f32> = seen.data().iter().map(|&v| v.into()).collect();
        let total: f32 = left.iter().sum();
        let mut by = vec![];
        for (id, layer) in over {
            let mut ops = vec![SceneOp::PushTransform([1., 0., 0., 1., -b.x(), -b.y()])];
            ops.extend_from_slice(layer);
            ops.push(SceneOp::PopTransform);
            let [width_pt, height_pt] = [w, h].map(|v| v as f32 / scale);
            let scene = SlideScene {
                width_pt,
                height_pt,
                ops,
                ..Default::default()
            };
            let Some(mut pix) = Pixmap::new(w, h) else {
                continue;
            };
            render_scene_to_surface(
                &scene,
                self.deck,
                0,
                self.media,
                self.fonts,
                &mut self.swash,
                &mut PixelSurface::new(pix.data_mut(), w, h),
                [0., 0., w as f32, h as f32],
            );
            let mut hides = 0.;
            for (l, p) in left.iter_mut().zip(pix.pixels()) {
                let part = *l * f32::from(p.alpha()) / 255.;
                *l -= part;
                hides += part;
            }
            if hides > 0. {
                by.push(*id);
            }
        }
        if total > 0. {
            (1. - left.iter().sum::<f32>() / total, by)
        } else {
            (0., vec![])
        }
    }
}

/// The laid-out text of a shape, a rectangle per run, in slide points.
fn text_area(scene: &SlideScene, id: u32) -> Option<Path> {
    let identity = Transform::identity();
    let mut area = tiny_skia::PathBuilder::new();
    for range in scene.shape_op_ranges.values() {
        let mut stack = vec![identity];
        for op in &scene.ops[range.clone()] {
            let top = *stack.last().unwrap_or(&identity);
            match op {
                SceneOp::PushTransform([a, b, c, d, tx, ty]) => {
                    stack.push(top.pre_concat(Transform::from_row(*a, *b, *c, *d, *tx, *ty)))
                }
                SceneOp::PopTransform => {
                    stack.pop();
                }
                SceneOp::DrawText { shape_id, runs, .. } if *shape_id == id => {
                    for run in runs.iter().filter(|r| !r.text.trim().is_empty()) {
                        let [x, y] = run.baseline;
                        let left = run.glyphs.iter().map(|g| g.x).fold(f32::MAX, f32::min);
                        let right = run.glyphs.iter().map(|g| g.x + g.w).fold(left, f32::max);
                        let (top_y, h) = (y - run.size_pt * 0.75, run.size_pt * 0.95);
                        let path = Rect::from_xywh(x + left, top_y, right - left, h)
                            .and_then(|r| tiny_skia::PathBuilder::from_rect(r).transform(top));
                        if let Some(path) = path {
                            area.push_path(&path)
                        }
                    }
                }
                _ => {}
            }
        }
    }
    area.finish()
}

impl SlideAudit<'_> {
    fn extend(
        &mut self,
        shape_id: u32,
        check: &'static str,
        message: String,
        covered_by: Vec<u32>,
        recommended: Option<Extent>,
    ) {
        self.extended.push(ExtendedFinding {
            slide_id: self.slide.slide_id,
            slide_index: self.slide.index,
            shape_id,
            check,
            severity: "warning",
            message,
            covered_by,
            recommended,
        })
    }

    /// Note a shape for `occlusion`: `path` in its local points under `m` in EMU.
    pub(super) fn drawn(&mut self, id: u32, path: &[PathCmd], m: &Affine2D, content: Content) {
        let emu = EMU_PER_PT as f64;
        let [tx, ty] = [m.tx / emu, m.ty / emu];
        let path = transformed(path, [m.a, m.b, m.c, m.d, tx, ty].map(|v| v as f32));
        self.drawn.push(Drawn { id, path, content })
    }

    /// Note a chart or table for `occlusion`.
    pub(super) fn frame(&mut self, id: u32, placed: Option<(Affine2D, [f32; 2])>) {
        if let Some((m, [w, h])) = placed {
            let outline = shape_geom(None, "rect", w, h).outline();
            self.drawn(id, &outline, &m, Content::Frame)
        }
    }

    /// How opaque a fill is, by its clearest part. An image fill counts as clear: the slide
    /// model does not say which image it is.
    pub(super) fn fill_alpha(&self, fill: &FillSpec) -> f32 {
        let alpha = |c| {
            let color = (self.inherit.theme).resolve(c, &self.inherit.color_map, None);
            color.map_or(0., |c| f32::from(c.a) / 255.)
        };
        match fill {
            FillSpec::Solid(c) => alpha(c),
            FillSpec::Gradient { stops, .. } if !stops.is_empty() => {
                stops.iter().map(|(_, c)| alpha(c)).fold(1., f32::min)
            }
            FillSpec::Pattern { bg: Some(c), .. } => alpha(c),
            _ => 0.,
        }
    }

    /// Text, pictures, charts, tables and panels that later shapes hide.
    pub(super) fn occlusion(
        &mut self,
        scene: &SlideScene,
        fonts: &mut FontSystem,
        media: &mut MediaCache,
    ) {
        let layers = layers(scene);
        // Shapes in both lists are in the same order; hidden ones have no layer.
        let mut at = 0;
        let mut shapes = vec![];
        for d in std::mem::take(&mut self.drawn) {
            if let Some(i) = layers[at..].iter().position(|l| l.0 == d.id) {
                shapes.push((d, layers[at + i].1.as_slice()));
                at += i + 1;
            }
        }
        let mut painter = Painter {
            deck: self.deck,
            fonts,
            media,
            swash: SwashCache::new(),
        };
        for (i, (d, _)) in shapes.iter().enumerate() {
            let text = matches!(d.content, Content::Text { .. });
            let text = text.then(|| text_area(scene, d.id)).flatten();
            let panel = (d.path.as_ref()).filter(|_| d.content != Content::Text { filled: false });
            let areas = [(text.as_ref(), "text"), (panel, "area")];
            let worst = areas.into_iter().find_map(|(area, what)| {
                let area = area?;
                let near = |o: &Drawn| {
                    let b = o.path.as_ref().map(|p| p.bounds());
                    o.content == Content::Frame
                        || b.is_some_and(|b| b.intersect(&area.bounds()).is_some())
                };
                let over: Vec<_> = (shapes[i + 1..].iter())
                    .filter(|(o, _)| near(o))
                    .map(|(o, layer)| (o.id, *layer))
                    .collect();
                let (share, by) = painter.hidden(area, &over);
                (share >= MIN_HIDDEN).then_some((share, what, by))
            });
            if let Some((share, what, by)) = worst {
                let percent = share * 100.;
                self.extend(
                    d.id,
                    "z_order_occlusion",
                    format!("{percent:.0}% of the {what} is hidden by shapes drawn over it; move or reorder them"),
                    by,
                    None,
                )
            }
        }
    }

    /// Whether a picture shows its image stretched, given its size `ext` on its own axes and
    /// `scale`, what its groups do to those.
    pub(super) fn aspect(
        &mut self,
        id: u32,
        part: &str,
        crop: Option<CropRect>,
        effects: &PictureEffects,
        ext: Extent,
        scale: [f64; 2],
    ) {
        let Some([iw, ih]) = self.image(part).and_then(|i| i.size) else {
            return;
        };
        let (w, h) = (ext.width as f64, ext.height as f64);
        let groups = (scale[0] / scale[1]).abs();
        // Tiles take neither the crop nor the insets of a stretched image.
        let (f, crop) = match effects.tile {
            Some(_) => Default::default(),
            None => (effects.fill_rect.unwrap_or_default(), crop),
        };
        let inset = |a: i32, b: i32| 1. - f64::from(a + b) / 100000.;
        let (fw, fh) = (w * inset(f.left, f.right), h * inset(f.top, f.bottom));
        let Some([_, _, dw, dh]) = crop_box([0., 0., fw as f32, fh as f32], crop) else {
            return;
        };
        // How far the image is stretched when it fills the frame, and as it is drawn.
        let framed = (f64::from(dw / iw) / f64::from(dh / ih)).abs() * groups;
        let stretch = match &effects.tile {
            Some(t) => (f64::from(t.sx) / f64::from(t.sy)).abs() * groups,
            None => framed,
        };
        let usable = |v: f64| v.is_finite() && v > 0.;
        if !usable(stretch) || !usable(framed) || stretch.max(1. / stretch) <= 1.05 {
            return;
        }
        let (more, less) = if stretch > 1. {
            ("wider", stretch)
        } else {
            ("taller", 1. / stretch)
        };
        let message = format!(
            "Picture is drawn {:.0}% {more} than its image",
            (less - 1.) * 100.
        );
        let size = Extent {
            width: (w / framed.max(1.)).round() as i64,
            height: (h * framed.min(1.)).round() as i64,
        };
        let Extent { width, height } = size;
        let advice = match &effects.tile {
            Some(t) => {
                let sy = (f64::from(t.sx) * groups).round();
                format!("set its tile sy to {sy}, or stretch one image over {width} x {height} EMU")
            }
            None => format!("resize it to {width} x {height} EMU, or crop it"),
        };
        let message = format!("{message}; {advice}");
        self.extend(id, "picture_aspect_distorted", message, vec![], Some(size))
    }

    /// Adjust values outside the range the preset's own guides allow in a shape of `size` EMU,
    /// which are drawn as the nearest allowed value.
    pub(super) fn adjusts(&mut self, id: u32, geom: Option<&ShapeGeom>, size: [f64; 2]) {
        let Some(ShapeGeom::Preset { name, av_lst }) = geom else {
            return;
        };
        for (adj, formula) in av_lst {
            let value = formula
                .strip_prefix("val ")
                .and_then(|v| v.trim().parse().ok());
            let Some(value) = value else { continue };
            let value: f64 = value;
            // Editors store whole numbers, so a limit between two allows both.
            let limits = adjust_limits(name, av_lst, adj, size)
                .into_iter()
                .map(|(lo, hi)| ((lo + 1e-6).floor(), (hi - 1e-6).ceil()));
            let refused = |&(lo, hi): &(f64, f64)| lo <= hi && !(lo..=hi).contains(&value);
            if let Some((lo, hi)) = limits.into_iter().find(refused) {
                let range = match (lo.is_finite(), hi.is_finite()) {
                    (true, true) => format!("{lo} to {hi}"),
                    (true, false) => format!("{lo} or more"),
                    _ => format!("{hi} or less"),
                };
                self.extend(
                    id,
                    "preset_adjust_refused",
                    format!("{name} {adj} is {value}, outside its range of {range}, so another value is drawn"),
                    vec![],
                    None,
                )
            }
        }
    }
}
