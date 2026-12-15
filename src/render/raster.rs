//! Replay point-space operations onto a pixel surface.
use super::{
    crop_box, geom_paths::to_tiny_skia_path, pattern_tile, reflection_pixmap, scene::*, soft_edge,
    tile_rects, FilteredLayers, MediaCache, PathCmd, Reflection,
};
use bitefoundry_pixel_ui::{
    linear_gradient, radial_gradient, rgba_to_premultiplied_pixmap, snapped_glyph, PixelSurface,
};
use bitefoundry_pptx::{CropRect, PptxDeck};
use cosmic_text::{CacheKey, FontSystem, SwashCache, SwashContent, SwashImage};
use std::collections::BTreeSet;
use tiny_skia::{
    FillRule, FilterQuality, GradientStop, LineCap, LineJoin, Mask, Paint, PathBuilder, Pattern,
    Pixmap, Rect, SpreadMode, Stroke, StrokeDash, Transform,
};

fn solid([r, g, b, a]: Color) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(r, g, b, a);
    p
}

fn paint(fill: &SceneFill) -> Option<Paint<'static>> {
    let stops = |list: &[(f32, Color)]| {
        list.iter()
            .map(|&(v, [r, g, b, a])| {
                GradientStop::new(v, tiny_skia::Color::from_rgba8(r, g, b, a))
            })
            .collect()
    };
    let mode = SpreadMode::Pad;
    let id = Transform::identity();
    let shader = match fill {
        SceneFill::Solid(c) => return Some(solid(*c)),
        SceneFill::LinearGradient {
            start,
            end,
            stops: s,
        } => linear_gradient(*start, *end, stops(s), mode, id)?,
        SceneFill::RadialGradient {
            center,
            radius,
            stops: s,
        } => radial_gradient(*center, 0., *center, *radius, stops(s), mode, id)?,
    };
    Some(Paint {
        shader,
        ..Default::default()
    })
}

fn stroke(width: f32, dash: &Option<Vec<f32>>, cap: StrokeCap, join: StrokeJoin) -> Stroke {
    Stroke {
        width,
        dash: dash.as_ref().and_then(|v| StrokeDash::new(v.clone(), 0.)),
        line_cap: match cap {
            StrokeCap::Butt => LineCap::Butt,
            StrokeCap::Square => LineCap::Square,
            StrokeCap::Round => LineCap::Round,
        },
        line_join: match join {
            StrokeJoin::Round => LineJoin::Round,
            StrokeJoin::Miter => LineJoin::Miter,
            StrokeJoin::Bevel => LineJoin::Bevel,
        },
        ..Default::default()
    }
}

/// Device pixels per point under `tx`.
fn px_per_pt(tx: Transform) -> f32 {
    tx.sx.hypot(tx.ky).max(tx.sy.hypot(tx.kx))
}

/// The clip of a raster replay.
enum Clip {
    /// The whole surface: tiny-skia takes no mask.
    Full,
    /// Nothing shows, so drawing waits for the matching `PopClip`.
    Empty,
    /// Whole device pixels `[l, t, r, b]`, masked only once something draws.
    Rect {
        bounds: [i32; 4],
        mask: Option<Mask>,
    },
    /// Fractional, turned and path clips.
    Mask(Mask),
}

impl Clip {
    fn bounds(&self, [w, h]: [u32; 2]) -> [i32; 4] {
        match self {
            Clip::Rect { bounds, .. } => *bounds,
            _ => [0, 0, w as i32, h as i32],
        }
    }

    /// A whole-pixel clip narrowed to the pixels `[l, t, r, b]`.
    fn and(&self, [l, t, r, b]: [i32; 4], size: [u32; 2]) -> Clip {
        let [cl, ct, cr, cb] = self.bounds(size);
        let bounds = [l.max(cl), t.max(ct), r.min(cr), b.min(cb)];
        if matches!(self, Clip::Empty) || bounds[0] >= bounds[2] || bounds[1] >= bounds[3] {
            Clip::Empty
        } else if bounds == [0, 0, size[0] as i32, size[1] as i32] {
            Clip::Full
        } else {
            Clip::Rect { bounds, mask: None }
        }
    }

    /// The clip narrowed to `r` under `tx`. None for an empty or invalid rectangle,
    /// which leaves the clip as it is, as in the PDF sink.
    fn rect(&self, [x, y, w, h]: [f32; 4], tx: Transform, size: [u32; 2]) -> Option<Clip> {
        let r = Rect::from_xywh(x, y, w, h).filter(|_| w > 0. && h > 0.)?;
        let d = r.transform(tx).filter(|_| tx.kx == 0. && tx.ky == 0.);
        let e = d.map(|d| [d.left(), d.top(), d.right(), d.bottom()]);
        match (self, e) {
            (Clip::Full | Clip::Rect { .. }, Some(e)) if e.iter().all(|v| v.fract() == 0.) => {
                Some(self.and(e.map(|v| v as i32), size))
            }
            _ => self.path(&PathBuilder::from_rect(r), tx, size),
        }
    }

    /// The clip narrowed to `p` under `tx`, with anti-aliased edges.
    fn path(&self, p: &tiny_skia::Path, tx: Transform, size: [u32; 2]) -> Option<Clip> {
        let mut m = match self {
            Clip::Empty => return Some(Clip::Empty),
            Clip::Mask(m) => m.clone(),
            _ => rect_mask(self.bounds(size), size)?,
        };
        m.intersect_path(p, FillRule::Winding, true, tx);
        Some(Clip::Mask(m))
    }

    /// The mask tiny-skia draws through: none for the whole surface. Skip `Empty` first.
    fn mask(&mut self, size: [u32; 2]) -> Option<&Mask> {
        match self {
            Clip::Rect { bounds, mask } => {
                if mask.is_none() {
                    *mask = rect_mask(*bounds, size);
                }
                mask.as_ref()
            }
            Clip::Mask(m) => Some(m),
            Clip::Full | Clip::Empty => None,
        }
    }
}

/// A mask showing the whole pixels `[l, t, r, b]` of the surface.
fn rect_mask([l, t, r, b]: [i32; 4], [w, h]: [u32; 2]) -> Option<Mask> {
    let mut m = Mask::new(w, h)?;
    let rows = m.data_mut().chunks_exact_mut(w as usize).take(b as usize);
    rows.skip(t as usize)
        .for_each(|row| row[l as usize..r as usize].fill(255));
    Some(m)
}

fn image(
    surf: &mut PixelSurface<'_>,
    pix: Option<&Pixmap>,
    r: [f32; 4],
    crop: Option<CropRect>,
    opacity: f32,
    tx: Transform,
    clip: &mut Clip,
) {
    let size = [surf.width(), surf.height()];
    let [x, y, w, h] = r;
    if matches!(clip, Clip::Empty) {
        return;
    }
    let Some(pix) = pix else {
        let mask = clip.mask(size);
        let mut card = |x, y, w, h, color| {
            if let Some(r) = Rect::from_xywh(x, y, w, h) {
                surf.fill_path_transformed(
                    &PathBuilder::from_rect(r),
                    &solid(color),
                    FillRule::Winding,
                    tx,
                    mask,
                );
            }
        };
        card(x, y, w, h, [233, 238, 244, 255]);
        card(
            x + w * 0.3,
            y + h * 0.47,
            w * 0.4,
            h * 0.06,
            [163, 176, 192, 255],
        );
        return;
    };
    let crop = crop.unwrap_or_default();
    let [l, t, right, bottom] =
        [crop.left, crop.top, crop.right, crop.bottom].map(|v| v as f32 / 100000.);
    let (cw, ch) = (1. - l - right, 1. - t - bottom);
    if cw <= 0. || ch <= 0. {
        return;
    }
    let (dw, dh) = (w / cw, h / ch);
    let map = Transform::from_row(
        dw / pix.width() as f32,
        0.,
        0.,
        dh / pix.height() as f32,
        x - l * dw,
        y - t * dh,
    );
    let mut cropped = (cw != 1. || ch != 1. || l != 0. || t != 0.)
        .then(|| clip.rect(r, tx, size))
        .flatten();
    let clip = cropped.as_mut().unwrap_or(clip);
    if !matches!(clip, Clip::Empty) {
        let (quality, mask) = (FilterQuality::Bilinear, clip.mask(size));
        surf.draw_pixmap(pix.as_ref(), tx.pre_concat(map), quality, opacity, mask);
    }
}

/// Pixels to widen a bold glyph by when its face has no bold weight of its own,
/// as PixelSurface widens direct glyphs.
fn faux_bold_px(fonts: &mut FontSystem, key: CacheKey, size_px: f32) -> usize {
    let regular = fonts
        .db()
        .face(key.font_id)
        .is_some_and(|f| f.weight.0 < 600)
        && fonts
            .get_font(key.font_id, key.font_weight)
            .is_some_and(|f| {
                f.as_swash()
                    .variations()
                    .find_by_tag(u32::from_be_bytes(*b"wght"))
                    .is_none()
            });
    if regular {
        (size_px / 24.).round().max(1.) as usize
    } else {
        0
    }
}

/// PixelSurface's direct glyph blend uses an axis-aligned clip. For rotated
/// glyphs or nested masks composite the coverage through the current matrix.
/// `widen` dilates mask coverage rightward for faux bold.
fn glyph_pixmap(img: &SwashImage, ink: Color, widen: usize) -> Option<Pixmap> {
    let p = img.placement;
    if img.content == SwashContent::Color {
        return rgba_to_premultiplied_pixmap(p.width, p.height, &img.data);
    }
    let stride = if img.content == SwashContent::Mask {
        1
    } else {
        4
    };
    let w = p.width as usize;
    let mut rgba = Vec::with_capacity((w + widen) * p.height as usize * 4);
    for row in img.data.chunks_exact(w.max(1) * stride) {
        for x in 0..w + widen {
            let cover = (x.saturating_sub(widen)..=x.min(w.saturating_sub(1)))
                .map(|i| row[i * stride + stride / 4])
                .max()
                .unwrap_or(0);
            rgba.extend_from_slice(&ink[..3]);
            rgba.push((u16::from(cover) * u16::from(ink[3]) / 255) as u8);
        }
    }
    rgba_to_premultiplied_pixmap(p.width + widen as u32, p.height, &rgba)
}

fn text(
    surf: &mut PixelSurface<'_>,
    run: &ShapedTextRun,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    tx: Transform,
    mask: Option<&Mask>,
    direct: Option<[i32; 4]>,
) {
    let [bx, by] = run.baseline;
    let scale = px_per_pt(tx);
    if scale <= 0. {
        return;
    }
    for g in &run.glyphs {
        let origin = if direct.is_some() {
            [tx.tx + bx * tx.sx, tx.ty + by * tx.sy]
        } else {
            [0., 0.]
        };
        let glyph = snapped_glyph(g, origin.map(f64::from), scale as f64);
        let Some(img) = swash.get_image(fonts, glyph.cache_key) else {
            continue;
        };
        if let Some(clip) = direct {
            surf.blend_glyph_image(fonts, &glyph, img, run.color, run.bold, clip);
        } else if let Some(pix) = glyph_pixmap(
            img,
            run.color,
            if run.bold && img.content == SwashContent::Mask {
                faux_bold_px(fonts, glyph.cache_key, run.size_pt * scale)
            } else {
                0
            },
        ) {
            let x = bx + (glyph.x + img.placement.left) as f32 / scale;
            let y = by + (glyph.y - img.placement.top) as f32 / scale;
            let map = Transform::from_row(1. / scale, 0., 0., 1. / scale, x, y);
            surf.draw_pixmap(
                pix.as_ref(),
                tx.pre_concat(map),
                FilterQuality::Bilinear,
                1.,
                mask,
            );
        }
    }
    if run.underline || run.strike {
        let x = run.glyphs.iter().map(|g| g.x).fold(f32::INFINITY, f32::min);
        let right = run.glyphs.iter().map(|g| g.x + g.w).fold(x, f32::max);
        for (on, offset) in [(run.underline, 0.1), (run.strike, -0.3)] {
            if on {
                if let Some(r) = Rect::from_xywh(
                    bx + x,
                    by + offset * run.size_pt,
                    right - x,
                    run.size_pt / 18.,
                ) {
                    surf.fill_path_transformed(
                        &PathBuilder::from_rect(r),
                        &solid(run.color),
                        FillRule::Winding,
                        tx,
                        mask,
                    );
                }
            }
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Public sink takes caller-owned font, media and surface resources"
)]
pub fn render_scene_to_surface(
    scene: &SlideScene,
    deck: &PptxDeck,
    deck_epoch: u64,
    media: &mut MediaCache,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    surf: &mut PixelSurface<'_>,
    dst_rect_px: [f32; 4],
) {
    let none = BTreeSet::new();
    render_scene_to_surface_filtered(
        scene,
        deck,
        deck_epoch,
        media,
        fonts,
        swash,
        surf,
        dst_rect_px,
        &none,
    );
}

/// [`render_scene_to_surface`] without the top-level shapes in `extra_hidden`,
/// such as slideshow builds still to come. Each top-level shape balances its own
/// transform and clip pushes, so the visible runs of ops replay on their own.
#[expect(
    clippy::too_many_arguments,
    reason = "Public sink takes caller-owned font, media and surface resources"
)]
pub fn render_scene_to_surface_filtered(
    scene: &SlideScene,
    deck: &PptxDeck,
    deck_epoch: u64,
    media: &mut MediaCache,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    surf: &mut PixelSurface<'_>,
    dst_rect_px: [f32; 4],
    extra_hidden: &BTreeSet<u32>,
) {
    if !(scene.width_pt > 0. && scene.height_pt > 0.) {
        return;
    }
    let [x, y, w, h] = dst_rect_px;
    if Rect::from_xywh(x, y, w, h).is_none() {
        return;
    }
    let tx = Transform::from_row(w / scene.width_pt, 0., 0., h / scene.height_pt, x, y);
    // The pixels a mask filled without anti-aliasing covers.
    let bounds = [x, y, x + w, y + h].map(|v| (v + 0.5).floor() as i32);
    let size = [surf.width(), surf.height()];
    let clip = || Clip::Full.and(bounds, size);
    if scene.hidden_shapes.is_empty() && extra_hidden.is_empty() {
        let ops = &scene.ops;
        render_ops(
            ops,
            deck,
            deck_epoch,
            media,
            fonts,
            swash,
            surf,
            tx,
            clip(),
            true,
        );
        return;
    }
    let mut skip: Vec<_> = (scene.hidden_shapes.iter().chain(extra_hidden))
        .filter_map(|id| scene.shape_op_ranges.get(id))
        .filter(|r| !r.is_empty())
        .cloned()
        .collect();
    skip.sort_by_key(|r| r.start);
    let end = scene.ops.len();
    let mut at = 0;
    for r in skip.into_iter().chain(std::iter::once(end..end)) {
        if r.start > at {
            let ops = &scene.ops[at..r.start];
            render_ops(
                ops,
                deck,
                deck_epoch,
                media,
                fonts,
                swash,
                surf,
                tx,
                clip(),
                true,
            );
        }
        at = at.max(r.end);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Internal op replay shares caller-owned render state and layer clip"
)]
fn render_ops(
    ops: &[SceneOp],
    deck: &PptxDeck,
    deck_epoch: u64,
    media: &mut MediaCache,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    surf: &mut PixelSurface<'_>,
    mut tx: Transform,
    mut clip: Clip,
    direct_text: bool,
) {
    let size = [surf.width(), surf.height()];
    let mut transforms = vec![];
    // The clips pushes replaced, or None where a push kept the clip.
    let mut clips = vec![];
    for op in ops {
        match op {
            SceneOp::PushTransform([a, b, c, d, e, f]) => {
                transforms.push(tx);
                tx = tx.pre_concat(Transform::from_row(*a, *b, *c, *d, *e, *f));
            }
            SceneOp::PopTransform => {
                if let Some(prev) = transforms.pop() {
                    tx = prev
                }
            }
            SceneOp::PushClip(r) => {
                let next = clip.rect(*r, tx, size);
                clips.push(next.map(|next| std::mem::replace(&mut clip, next)));
            }
            SceneOp::PushClipPath(path) => {
                let next = to_tiny_skia_path(path).and_then(|p| clip.path(&p, tx, size));
                clips.push(next.map(|next| std::mem::replace(&mut clip, next)));
            }
            SceneOp::PopClip => {
                if let Some(Some(prev)) = clips.pop() {
                    clip = prev
                }
            }
            _ if matches!(clip, Clip::Empty) => {}
            SceneOp::FillPath {
                path,
                fill,
                even_odd,
            } => {
                let rule = if *even_odd {
                    FillRule::EvenOdd
                } else {
                    FillRule::Winding
                };
                if let (Some(p), Some(ink)) = (to_tiny_skia_path(path), paint(fill)) {
                    surf.fill_path_transformed(&p, &ink, rule, tx, clip.mask(size));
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
                if let Some(p) = to_tiny_skia_path(path) {
                    let s = stroke(*width_pt, dash, *cap, *join);
                    surf.stroke_path_transformed(&p, &solid(*color), &s, tx, clip.mask(size));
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
                if let (Some(p), Some(ink)) = (to_tiny_skia_path(path), paint(fill)) {
                    let s = stroke(*width_pt, dash, *cap, *join);
                    surf.stroke_path_transformed(&p, &ink, &s, tx, clip.mask(size));
                }
            }
            SceneOp::PatternFill {
                path,
                preset,
                fg,
                bg,
            } => {
                if let (Some(p), Some(tile)) =
                    (to_tiny_skia_path(path), pattern_tile(preset, *fg, *bg))
                {
                    let ink = Paint {
                        shader: Pattern::new(
                            tile.as_ref(),
                            SpreadMode::Repeat,
                            FilterQuality::Nearest,
                            1.,
                            Transform::from_scale(0.75, 0.75),
                        ),
                        ..Default::default()
                    };
                    let mask = clip.mask(size);
                    surf.fill_path_transformed(&p, &ink, FillRule::Winding, tx, mask);
                }
            }
            SceneOp::EffectLayer { path, effect } => {
                let s = px_per_pt(tx);
                let layer = (s > 0.).then(|| media.effect(path, effect, s)).flatten();
                if let Some((pix, [ex, ey, ..])) = layer.as_deref() {
                    let map = Transform::from_row(1. / s, 0., 0., 1. / s, *ex, *ey);
                    let (quality, mask) = (FilterQuality::Bilinear, clip.mask(size));
                    surf.draw_pixmap(pix.as_ref(), tx.pre_concat(map), quality, 1., mask);
                }
            }
            SceneOp::FilteredGroup {
                rect_pt,
                outline,
                soft_edge_pt,
                reflection,
                ops,
            } => {
                let scale = px_per_pt(tx);
                // Skip groups wholly outside the clip, counting blur and reflection.
                let ([x, y, w, h], [dx, dy]) = (*rect_pt, reflection.map_or([0.; 2], |r| r.offset));
                let h = if reflection.is_some() { 2. * h } else { h };
                let pad =
                    1. / scale + soft_edge_pt.unwrap_or(0.) + reflection.map_or(0., |r| r.blur_pt);
                let g = Rect::from_xywh(x + dx.min(0.), y + dy.min(0.), w + dx.abs(), h + dy.abs());
                let [l, t, r, b] = clip.bounds(size).map(|v| v as f32);
                if g.and_then(|g| g.outset(pad, pad)?.transform(tx))
                    .is_some_and(|g| {
                        g.right() <= l || g.left() >= r || g.bottom() <= t || g.top() >= b
                    })
                {
                    continue;
                }
                let group = media.filtered(deck_epoch, op, scale, |media| {
                    let r = reflection.as_ref();
                    rasterize_filtered_group(
                        *rect_pt,
                        outline,
                        *soft_edge_pt,
                        r,
                        ops,
                        scale,
                        deck,
                        deck_epoch,
                        media,
                        fonts,
                        swash,
                    )
                });
                let Some((layer, s, reflected)) = group.as_deref() else {
                    continue;
                };
                let reflected = reflected.iter().map(|(p, [x, y, ..])| (p, [*x, *y]));
                for (pix, [x, y]) in reflected.chain([(layer, [rect_pt[0], rect_pt[1]])]) {
                    let map = Transform::from_row(1. / s, 0., 0., 1. / s, x, y);
                    let (quality, mask) = (FilterQuality::Bilinear, clip.mask(size));
                    surf.draw_pixmap(pix.as_ref(), tx.pre_concat(map), quality, 1., mask);
                }
            }
            SceneOp::DrawImage {
                media_part,
                rect_pt,
                src_crop,
                opacity,
                effects,
            } => {
                let entry = media.get_with(deck, deck_epoch, media_part, effects);
                match (&effects.tile, entry.pixmap.as_deref()) {
                    (Some(tile), Some(pix)) => {
                        if let Some(mut clip) = clip.rect(*rect_pt, tx, size) {
                            for r in tile_rects(*rect_pt, tile, [pix.width(), pix.height()]) {
                                image(surf, Some(pix), r, None, *opacity, tx, &mut clip);
                            }
                        }
                    }
                    (_, pix) => image(surf, pix, *rect_pt, *src_crop, *opacity, tx, &mut clip),
                }
            }
            SceneOp::DrawSvg {
                svg,
                rect_pt,
                src_crop,
                opacity,
            } => {
                let s = px_per_pt(tx);
                let pix = crop_box(*rect_pt, *src_crop).and_then(|[_, _, w, h]| {
                    let size = [w, h].map(|v| (v * s).ceil().clamp(1., 4096.) as u32);
                    media.svg(fonts, svg, size)
                });
                image(
                    surf,
                    pix.as_deref(),
                    *rect_pt,
                    *src_crop,
                    *opacity,
                    tx,
                    &mut clip,
                );
            }
            SceneOp::DrawText { runs, .. } => {
                // Unclipped slide text blends straight onto the pixel grid when nothing turns
                // or skews it. Clipped text, and its faux italic, goes through the mask.
                let uniform = tx.kx == 0. && tx.ky == 0. && tx.sx == tx.sy && tx.sx > 0.;
                let direct = direct_text && clips.is_empty() && !matches!(clip, Clip::Mask(_));
                let direct = (direct && uniform).then(|| clip.bounds(size));
                let mask = clip.mask(size);
                for run in runs {
                    text(surf, run, fonts, swash, tx, mask, direct);
                }
            }
        }
    }
}

/// Render a `FilteredGroup` into a local offscreen pixmap, returning the layer,
/// effective pixels per point, and optional reflection pixmap with point rect.
#[expect(
    clippy::too_many_arguments,
    reason = "Shared offscreen filter helper for both raster and PDF sinks"
)]
pub(crate) fn rasterize_filtered_group(
    rect_pt: [f32; 4],
    outline: &[PathCmd],
    soft_edge_pt: Option<f32>,
    reflection: Option<&Reflection>,
    ops: &[SceneOp],
    scale: f32,
    deck: &PptxDeck,
    deck_epoch: u64,
    media: &mut MediaCache,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
) -> Option<FilteredLayers> {
    let [rx, ry, rw, rh] = rect_pt;
    if !(rw > 0. && rh > 0. && scale > 0.) {
        return None;
    }
    let s = scale.min(4096. / rw).min(4096. / rh);
    let pw = (rw * s).ceil().clamp(1., 4096.) as u32;
    let ph = (rh * s).ceil().clamp(1., 4096.) as u32;
    let mut layer = Pixmap::new(pw, ph)?;
    let mut layer_surf = PixelSurface::new(layer.data_mut(), pw, ph);
    let local_tx = Transform::from_row(s, 0., 0., s, -rx * s, -ry * s);
    render_ops(
        ops,
        deck,
        deck_epoch,
        media,
        fonts,
        swash,
        &mut layer_surf,
        local_tx,
        Clip::Full,
        false,
    );
    if let Some(rad) = soft_edge_pt {
        soft_edge(&mut layer, rect_pt, outline, rad, s);
    }
    let reflected = reflection.and_then(|r| reflection_pixmap(&layer, rect_pt, r, s));
    Some((layer, s, reflected))
}

pub fn render_slide_rgba(
    deck: &PptxDeck,
    slide_id: u32,
    width_px: u32,
    height_px: u32,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    media: &mut MediaCache,
) -> anyhow::Result<Vec<u8>> {
    // Standalone renders have no session epoch and may share a cache across decks.
    // The top bit keeps package revisions apart from `studio_media_key`.
    let key = deck.package().revision() | (1u64 << 63);
    render_slide_pixmap(
        deck, slide_id, key, width_px, height_px, fonts, swash, media,
    )
    .map(Pixmap::take)
}

/// A slide drawn into a new pixmap, with media cached under `media_key`.
#[expect(
    clippy::too_many_arguments,
    reason = "Slide raster entry point shares caller-owned render state"
)]
pub(crate) fn render_slide_pixmap(
    deck: &PptxDeck,
    slide_id: u32,
    media_key: u64,
    width_px: u32,
    height_px: u32,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    media: &mut MediaCache,
) -> anyhow::Result<Pixmap> {
    let scene = SlideScene::build(deck, slide_id, fonts)?;
    let mut pix = Pixmap::new(width_px, height_px)
        .ok_or_else(|| anyhow::anyhow!("Invalid slide raster dimensions"))?;
    let mut surface = PixelSurface::new(pix.data_mut(), width_px, height_px);
    let dst = [0., 0., width_px as f32, height_px as f32];
    render_scene_to_surface(
        &scene,
        deck,
        media_key,
        media,
        fonts,
        swash,
        &mut surface,
        dst,
    );
    Ok(pix)
}

/// The media key of a studio session at `media_epoch`; its top bit is clear.
pub(crate) fn studio_media_key(session_id: u64, media_epoch: u64) -> u64 {
    super::hash(&[&session_id.to_le_bytes(), &media_epoch.to_le_bytes()]) & !(1u64 << 63)
}

#[cfg(test)]
mod tests {
    use super::super::scene::tests::{deck, sp};
    use super::*;
    use cosmic_text::fontdb;

    const SIZE: [u32; 2] = [64, 48];

    fn draw(ops: &[SceneOp], deck: &PptxDeck, fonts: &mut FontSystem, clip: Clip) -> Pixmap {
        let mut pix = Pixmap::new(SIZE[0], SIZE[1]).unwrap();
        let mut surf = PixelSurface::new(pix.data_mut(), SIZE[0], SIZE[1]);
        let (media, swash) = (&mut MediaCache::new(), &mut SwashCache::new());
        let tx = Transform::identity();
        render_ops(ops, deck, 0, media, fonts, swash, &mut surf, tx, clip, true);
        pix
    }

    fn fill(color: Color) -> SceneOp {
        let path = vec![
            PathCmd::MoveTo(-10., -10.),
            PathCmd::LineTo(100., -10.),
            PathCmd::LineTo(100., 100.),
            PathCmd::LineTo(-10., 100.),
            PathCmd::Close,
        ];
        let fill = SceneFill::Solid(color);
        SceneOp::FillPath {
            path,
            fill,
            even_odd: false,
        }
    }

    fn no_fonts() -> FontSystem {
        FontSystem::new_with_locale_and_db("en-US".into(), fontdb::Database::new())
    }

    #[test]
    fn whole_surface_clips_take_no_mask() {
        let id = Transform::identity();
        let mut full = Clip::Full.rect([0., 0., 64., 48.], id, SIZE).unwrap();
        assert!(matches!(full, Clip::Full) && full.mask(SIZE).is_none());
        let past = Clip::Full.rect([-8., -8., 80., 64.], id, SIZE);
        assert!(matches!(past, Some(Clip::Full)));
        let scaled = Clip::Full.rect([0., 0., 32., 24.], Transform::from_scale(2., 2.), SIZE);
        assert!(matches!(scaled, Some(Clip::Full)));
        assert!(Clip::Full.rect([0., 0., 0., 10.], id, SIZE).is_none());
    }

    #[test]
    fn empty_clips_skip_drawing_until_popped() {
        let d = PptxDeck::blank().unwrap();
        let ops = [
            SceneOp::PushClip([100., 100., 10., 10.]),
            fill([255, 0, 0, 255]),
            SceneOp::PushClip([0., 0., 64., 48.]),
            fill([255, 0, 0, 255]),
            SceneOp::PopClip,
            SceneOp::PopClip,
        ];
        let pix = draw(&ops, &d, &mut no_fonts(), Clip::Full);
        assert!(pix.data().iter().all(|&v| v == 0));
        let ops = [&ops[..], &[fill([0, 0, 255, 255])]].concat();
        let pix = draw(&ops, &d, &mut no_fonts(), Clip::Full);
        assert!(pix.data().chunks(4).all(|p| p == [0, 0, 255, 255]));
    }

    #[test]
    fn nested_whole_pixel_clips_narrow_to_a_rectangle() {
        let tx = Transform::from_translate(4., 2.);
        let outer = Clip::Full.rect([0., 0., 40., 30.], tx, SIZE).unwrap();
        let mut inner = outer.rect([20., 10., 40., 40.], tx, SIZE).unwrap();
        assert!(matches!(
            inner,
            Clip::Rect {
                bounds: [24, 12, 44, 32],
                mask: None
            }
        ));
        let mask = inner.mask(SIZE).unwrap();
        for (i, &v) in mask.data().iter().enumerate() {
            let (x, y) = (i % 64, i / 64);
            let inside = (24..44).contains(&x) && (12..32).contains(&y);
            assert_eq!(v, if inside { 255 } else { 0 }, "{x},{y}");
        }
    }

    #[test]
    fn fractional_and_turned_clips_match_the_anti_aliased_path() {
        let r = [10.5, 6.25, 30., 20.];
        let path = PathBuilder::from_rect(Rect::from_xywh(r[0], r[1], r[2], r[3]).unwrap());
        let d = PptxDeck::blank().unwrap();
        for tx in [
            Transform::identity(),
            Transform::from_rotate_at(30., 32., 24.),
        ] {
            let mut clip = Clip::Full.rect(r, tx, SIZE).unwrap();
            let mut want = Mask::new(SIZE[0], SIZE[1]).unwrap();
            want.fill_path(&path, FillRule::Winding, true, tx);
            let got = clip.mask(SIZE).unwrap().data().to_vec();
            assert!(matches!(clip, Clip::Mask(_)));
            assert!(got
                .iter()
                .zip(want.data())
                .all(|(a, b)| a.abs_diff(*b) <= 1));
            // Paint shows only where the clip does.
            let pix = draw(&[fill([0, 0, 0, 255])], &d, &mut no_fonts(), clip);
            for (p, m) in pix.data().chunks(4).zip(&got) {
                assert!(p[3].abs_diff(*m) <= 1);
            }
        }
        // A fractional clip inside a whole-pixel one stays inside it.
        let id = Transform::identity();
        let outer = Clip::Full.rect([0., 0., 20., 20.], id, SIZE).unwrap();
        let mut clip = outer.rect(r, id, SIZE).unwrap();
        let mask = clip.mask(SIZE).unwrap();
        for (i, &v) in mask.data().iter().enumerate() {
            assert!(i % 64 < 20 && i / 64 < 20 || v == 0);
        }
        assert_eq!(mask.data()[15 * 64 + 15], 255);
    }

    #[test]
    fn slide_text_draws_direct_inside_whole_pixels_and_through_masks_otherwise() {
        let mut fonts = FontSystem::new();
        let d = deck(&sp(2, 0, "", "<a:bodyPr/>", "Clip text"), |_| {});
        let scene = SlideScene::build(&d, 256, &mut fonts).unwrap();
        // The text box, shifted up so it fills the surface.
        let ops = [
            &[SceneOp::PushTransform([1., 0., 0., 1., 0., -30.])],
            &scene.ops[..],
            &[SceneOp::PopTransform],
        ]
        .concat();
        let mut draw = |clip| draw(&ops, &d, &mut fonts, clip);
        let left = [0, 0, 32, 48];
        let full = draw(Clip::Full);
        let direct = draw(Clip::Full.and(left, SIZE));
        let masked = draw(Clip::Mask(rect_mask([0, 0, 64, 48], SIZE).unwrap()));
        let masked_left = draw(Clip::Mask(rect_mask(left, SIZE).unwrap()));
        let px = |p: &Pixmap, i: usize| p.data()[i * 4..i * 4 + 4].to_vec();
        for i in 0..64 * 48 {
            let (want, masked_want) = if i % 64 < 32 {
                (px(&full, i), px(&masked, i))
            } else {
                (vec![0; 4], vec![0; 4])
            };
            assert_eq!((px(&direct, i), px(&masked_left, i)), (want, masked_want));
        }
        let inked = |p: &Pixmap| p.data().chunks(4).any(|p| p[0] < 128);
        assert!(fonts.db().is_empty() || (inked(&full) && inked(&masked)));
    }

    #[test]
    fn filtered_render_leaves_out_extra_hidden_shapes() {
        let mut fonts = FontSystem::new();
        let boxes = sp(2, 0, "", "<a:bodyPr/>", "") + &sp(3, 4572000, "", "<a:bodyPr/>", "");
        let d = deck(&boxes, |_| {});
        let scene = SlideScene::build(&d, 256, &mut fonts).unwrap();
        let (w, h) = (scene.width_pt as u32, scene.height_pt as u32);
        let mut render = |hidden: &[u32]| {
            let mut pix = Pixmap::new(w, h).unwrap();
            let mut surf = PixelSurface::new(pix.data_mut(), w, h);
            let (media, swash) = (&mut MediaCache::new(), &mut SwashCache::new());
            let dst = [0., 0., w as f32, h as f32];
            let hidden = hidden.iter().copied().collect();
            render_scene_to_surface_filtered(
                &scene, &d, 0, media, &mut fonts, swash, &mut surf, dst, &hidden,
            );
            pix
        };
        // Inside each 144 x 36 pt box at y 36 pt: the first at x 0, the second at x 360.
        let fill = |p: &Pixmap, x: u32| p.data()[((70 * w + x) * 4) as usize..][..4].to_vec();
        let all = render(&[]);
        assert_eq!(
            (fill(&all, 140), fill(&all, 500)),
            (vec![0xDD, 0xEE, 0xFF, 255], vec![0xDD, 0xEE, 0xFF, 255])
        );
        let some = render(&[2]);
        assert_ne!(fill(&some, 140), fill(&all, 140));
        assert_eq!(fill(&some, 500), fill(&all, 500));
    }
}
