//! Checks reported apart from `findings`, whose names and counts clients rely on: broken
//! relationships of the package, and geometry that hides, stretches or is ignored.
use super::{SlideAudit, STRICT_COVER};
use crate::render::{
    crop_box, decode,
    geom_paths::{shape_geom, to_tiny_skia_path},
    presets_187::adjust_limits,
    svg_tree, vector_media, PathCmd, SceneAffine, SceneOp, SlideScene,
};
use bitefoundry_pptx::{
    media::EMU_PER_PT, shapes::Affine2D, CropRect, FillSpec, OpcPackage, PictureEffects, PptxDeck,
    ShapeGeom,
};
use serde::Serialize;
use tiny_skia::{FillRule, Mask, Path, Rect, Transform};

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
    opaque: bool,
}

pub(super) fn image_info(deck: &PptxDeck, part: &str) -> Option<ImageInfo> {
    if let Some(svg) = vector_media(deck, part) {
        let size =
            svg_tree(&svg, Default::default()).map(|t| [t.size().width(), t.size().height()]);
        return Some(ImageInfo {
            size,
            opaque: false,
        });
    }
    let image = decode(&deck.package().read_part(part).ok()?)?;
    Some(ImageInfo {
        size: Some([image.width() as f32, image.height() as f32]),
        opaque: image.pixels().iter().all(|p| p.alpha() == 255),
    })
}

/// A drawn shape, in drawing order.
pub(super) struct Drawn {
    id: u32,
    /// Its outline in slide points.
    path: Option<Path>,
    /// How much it hides of what is below, 0 to 1.
    alpha: f32,
    /// Pictures, charts and tables show nothing under a shape; on a filled panel, content
    /// within its bounds belongs there.
    strict: bool,
}

/// Samples along the longer side of the area a check looks at.
const SAMPLES: f32 = 96.;
/// Hidden share from which a shape is reported.
const MIN_HIDDEN: f32 = 0.2;

fn transformed(path: &[PathCmd], m: SceneAffine) -> Option<Path> {
    let [a, b, c, d, tx, ty] = m;
    to_tiny_skia_path(path)?.transform(Transform::from_row(a, b, c, d, tx, ty))
}

/// The share of `area` hidden by shapes of the given outlines and opacities.
fn hidden(area: &Path, over: &[&Drawn]) -> f32 {
    if over.is_empty() {
        return 0.;
    }
    let b = area.bounds();
    let scale = SAMPLES / b.width().max(b.height()).max(0.01);
    let side = |v: f32| (v * scale).ceil().max(1.) as u32;
    let to_grid = Transform::from_translate(-b.x(), -b.y()).post_scale(scale, scale);
    let mask = |path: &Path| {
        let mut mask = Mask::new(side(b.width()), side(b.height()))?;
        mask.fill_path(path, FillRule::Winding, true, to_grid);
        Some(mask)
    };
    let Some(seen) = mask(area) else { return 0. };
    let mut left: Vec<f32> = seen.data().iter().map(|&v| v.into()).collect();
    let total: f32 = left.iter().sum();
    for d in over {
        if let Some(m) = d.path.as_ref().and_then(mask) {
            for (l, &v) in left.iter_mut().zip(m.data()) {
                *l *= 1. - d.alpha * f32::from(v) / 255.;
            }
        }
    }
    if total > 0. {
        1. - left.iter().sum::<f32>() / total
    } else {
        0.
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
    pub(super) fn drawn(
        &mut self,
        id: u32,
        path: &[PathCmd],
        m: &Affine2D,
        alpha: f32,
        strict: bool,
    ) {
        let emu = EMU_PER_PT as f64;
        let [tx, ty] = [m.tx / emu, m.ty / emu];
        let path = transformed(path, [m.a, m.b, m.c, m.d, tx, ty].map(|v| v as f32));
        self.drawn.push(Drawn {
            id,
            path,
            alpha,
            strict,
        })
    }

    /// A chart or table, which later shapes may hide.
    pub(super) fn frame(&mut self, id: u32, placed: Option<(Affine2D, [f32; 2])>) {
        if let Some((m, [w, h])) = placed {
            self.drawn(id, &shape_geom(None, "rect", w, h).outline(), &m, 0., true)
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

    /// The opacity of a picture; one with see-through pixels counts as clear.
    pub(super) fn picture_alpha(&mut self, part: &str, effects: &PictureEffects) -> f32 {
        let opaque = self.image(part).is_some_and(|i| i.opaque);
        let alpha = effects.alpha_mod_fix.map_or(1., |a| a as f32 / 100000.);
        if opaque {
            alpha.clamp(0., 1.)
        } else {
            0.
        }
    }

    /// Text, pictures, charts, tables and panels that later shapes hide.
    pub(super) fn occlusion(&mut self, scene: &SlideScene) {
        let slide = scene.width_pt * scene.height_pt;
        let visible = |d: &&Drawn| scene.hit_bounds.iter().any(|h| h.shape_id == d.id);
        let all = std::mem::take(&mut self.drawn);
        let drawn: Vec<&Drawn> = all.iter().filter(visible).collect();
        for (i, d) in drawn.iter().enumerate() {
            let text = (!d.strict).then(|| text_area(scene, d.id)).flatten();
            let above = |area: &Path| -> Vec<&Drawn> {
                let touches = |o: &&&Drawn| {
                    let b = o.path.as_ref().map(|p| p.bounds());
                    o.alpha > 0. && b.is_some_and(|b| b.intersect(&area.bounds()).is_some())
                };
                drawn[i + 1..].iter().filter(touches).copied().collect()
            };
            let mut worst = (0., "text", vec![]);
            if let Some(area) = &text {
                let over = above(area);
                worst = (hidden(area, &over), "text", over);
            }
            let panel = d.path.as_ref().filter(|p| {
                let b = p.bounds();
                // Shapes over a slide-wide backdrop are what it is for.
                (d.strict || d.alpha > 0.) && b.width() * b.height() < 0.8 * slide
            });
            if let Some(area) = panel.filter(|_| worst.0 < MIN_HIDDEN) {
                let mut over = above(area);
                let mut share = hidden(area, &over);
                if !d.strict && share < STRICT_COVER {
                    let b = area.bounds();
                    let within = |o: &&Drawn| {
                        o.path.as_ref().is_some_and(|p| {
                            let o = p.bounds();
                            o.left() >= b.left() - 0.5
                                && o.top() >= b.top() - 0.5
                                && o.right() <= b.right() + 0.5
                                && o.bottom() <= b.bottom() + 0.5
                        })
                    };
                    over.retain(|o| !within(o));
                    share = hidden(area, &over);
                }
                worst = (share, "area", over);
            }
            let (share, what, over) = worst;
            if share >= MIN_HIDDEN {
                let percent = share * 100.;
                self.extend(
                    d.id,
                    "z_order_occlusion",
                    format!("{percent:.0}% of the {what} is hidden by shapes drawn over it; move or reorder them"),
                    over.iter().map(|o| o.id).collect(),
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
        let stretch = if let Some(t) = &effects.tile {
            f64::from(t.sx) / f64::from(t.sy)
        } else {
            let f = effects.fill_rect.unwrap_or_default();
            let inset = |a: i32, b: i32| 1. - f64::from(a + b) / 100000.;
            let (fw, fh) = (w * inset(f.left, f.right), h * inset(f.top, f.bottom));
            let Some([_, _, dw, dh]) = crop_box([0., 0., fw as f32, fh as f32], crop) else {
                return;
            };
            f64::from(dw / iw) * scale[0] / (f64::from(dh / ih) * scale[1])
        };
        let stretch = stretch.abs();
        if !stretch.is_finite() || stretch == 0. || stretch.max(1. / stretch) <= 1.05 {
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
        let (message, recommended) = if effects.tile.is_some() {
            (format!("{message}; give its tiles equal sx and sy"), None)
        } else {
            let size = Extent {
                width: (w / stretch.max(1.)).round() as i64,
                height: (h * stretch.min(1.)).round() as i64,
            };
            let Extent { width, height } = size;
            let advice = format!("{message}; resize it to {width} x {height} EMU, or crop it");
            (advice, Some(size))
        };
        self.extend(id, "picture_aspect_distorted", message, vec![], recommended)
    }

    /// Adjust values outside the range the preset's own guides allow, which are drawn as the
    /// nearest allowed value. Limits that depend on the shape's size are not checked: resizing
    /// a shape leaves such values behind.
    pub(super) fn adjusts(&mut self, id: u32, geom: Option<&ShapeGeom>) {
        let Some(ShapeGeom::Preset { name, av_lst }) = geom else {
            return;
        };
        for (adj, formula) in av_lst {
            let value = formula
                .strip_prefix("val ")
                .and_then(|v| v.trim().parse().ok());
            let Some(value) = value else { continue };
            let value: f64 = value;
            let limits = adjust_limits(name, adj);
            let refused = |(lo, hi): &(Option<f64>, Option<f64>)| {
                lo.is_some_and(|lo| value < lo) || hi.is_some_and(|hi| value > hi)
            };
            if let Some((lo, hi)) = limits.into_iter().find(refused) {
                let range = match (lo, hi) {
                    (Some(lo), Some(hi)) => format!("{lo} to {hi}"),
                    (Some(lo), None) => format!("{lo} or more"),
                    (_, hi) => format!("{} or less", hi.unwrap_or_default()),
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
