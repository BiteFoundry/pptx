//! Replay point-space operations onto a pixel surface.
use super::{
    crop_box, geom_paths::to_tiny_skia_path, pattern_tile, reflection_pixmap, scene::*, soft_edge,
    tile_rects, MediaCache, PathCmd, Reflection,
};
use bitefoundry_pixel_ui::{
    linear_gradient, radial_gradient, rgba_to_premultiplied_pixmap, snapped_glyph, PixelSurface,
};
use bitefoundry_pptx::{CropRect, PptxDeck};
use cosmic_text::{CacheKey, FontSystem, SwashCache, SwashContent, SwashImage};
use std::hash::{DefaultHasher, Hasher};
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

/// None for an empty or invalid rectangle, which the PDF sink skips as a clip too.
fn intersect(mask: &Mask, [x, y, w, h]: [f32; 4], tx: Transform) -> Option<Mask> {
    let r = Rect::from_xywh(x, y, w, h).filter(|_| w > 0. && h > 0.)?;
    let mut m = mask.clone();
    m.intersect_path(&PathBuilder::from_rect(r), FillRule::Winding, true, tx);
    Some(m)
}

fn image(
    surf: &mut PixelSurface<'_>,
    pix: Option<&Pixmap>,
    r: [f32; 4],
    crop: Option<CropRect>,
    opacity: f32,
    tx: Transform,
    mask: &Mask,
) {
    let [x, y, w, h] = r;
    let Some(pix) = pix else {
        let mut card = |x, y, w, h, color| {
            if let Some(r) = Rect::from_xywh(x, y, w, h) {
                surf.fill_path_transformed(
                    &PathBuilder::from_rect(r),
                    &solid(color),
                    FillRule::Winding,
                    tx,
                    Some(mask),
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
    let clip = (cw != 1. || ch != 1. || l != 0. || t != 0.)
        .then(|| intersect(mask, r, tx))
        .flatten();
    surf.draw_pixmap(
        pix.as_ref(),
        tx.pre_concat(map),
        FilterQuality::Bilinear,
        opacity,
        Some(clip.as_ref().unwrap_or(mask)),
    );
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
    mask: &Mask,
    direct: Option<[i32; 4]>,
) {
    let [bx, by] = run.baseline;
    let scale = px_per_pt(tx);
    if scale <= 0. {
        return;
    }
    for g in &run.glyphs {
        let origin = if direct.is_some() {
            [tx.tx + bx * scale, tx.ty + by * scale]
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
                Some(mask),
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
                        Some(mask),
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
    if !(scene.width_pt > 0. && scene.height_pt > 0.) {
        return;
    }
    let [x, y, w, h] = dst_rect_px;
    let Some(dst) = Rect::from_xywh(x, y, w, h) else {
        return;
    };
    let tx = Transform::from_row(w / scene.width_pt, 0., 0., h / scene.height_pt, x, y);
    let Some(mut mask) = Mask::new(surf.width(), surf.height()) else {
        return;
    };
    mask.fill_path(
        &PathBuilder::from_rect(dst),
        FillRule::Winding,
        false,
        Transform::identity(),
    );
    let direct_clip = Some([x, y, x + w, y + h].map(|v| v.round() as i32));
    render_ops(
        &scene.ops,
        deck,
        deck_epoch,
        media,
        fonts,
        swash,
        surf,
        tx,
        mask,
        direct_clip,
    );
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
    mut mask: Mask,
    direct_clip: Option<[i32; 4]>,
) {
    let mut transforms = vec![];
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
            // Invalid and empty clips stay unpushed, as in the PDF sink.
            SceneOp::PushClip(r) => {
                let next = intersect(&mask, *r, tx);
                clips.push(mask.clone());
                if let Some(next) = next {
                    mask = next;
                }
            }
            SceneOp::PushClipPath(path) => {
                clips.push(mask.clone());
                if let Some(p) = to_tiny_skia_path(path) {
                    mask.intersect_path(&p, FillRule::Winding, true, tx);
                }
            }
            SceneOp::PopClip => {
                if let Some(prev) = clips.pop() {
                    mask = prev
                }
            }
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
                    surf.fill_path_transformed(&p, &ink, rule, tx, Some(&mask));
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
                    surf.stroke_path_transformed(&p, &solid(*color), &s, tx, Some(&mask));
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
                    surf.stroke_path_transformed(&p, &ink, &s, tx, Some(&mask));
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
                    surf.fill_path_transformed(&p, &ink, FillRule::Winding, tx, Some(&mask));
                }
            }
            SceneOp::EffectLayer { path, effect } => {
                let s = px_per_pt(tx);
                let layer = (s > 0.).then(|| media.effect(path, effect, s)).flatten();
                if let Some((pix, [ex, ey, ..])) = layer.as_deref() {
                    let map = Transform::from_row(1. / s, 0., 0., 1. / s, *ex, *ey);
                    surf.draw_pixmap(
                        pix.as_ref(),
                        tx.pre_concat(map),
                        FilterQuality::Bilinear,
                        1.,
                        Some(&mask),
                    );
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
                if let Some((layer, s, reflected)) = rasterize_filtered_group(
                    *rect_pt,
                    outline,
                    *soft_edge_pt,
                    reflection.as_ref(),
                    ops,
                    scale,
                    deck,
                    deck_epoch,
                    media,
                    fonts,
                    swash,
                ) {
                    if let Some((rpix, [rx, ry, ..])) = reflected {
                        let map = Transform::from_row(1. / s, 0., 0., 1. / s, rx, ry);
                        surf.draw_pixmap(
                            rpix.as_ref(),
                            tx.pre_concat(map),
                            FilterQuality::Bilinear,
                            1.,
                            Some(&mask),
                        );
                    }
                    let map = Transform::from_row(1. / s, 0., 0., 1. / s, rect_pt[0], rect_pt[1]);
                    surf.draw_pixmap(
                        layer.as_ref(),
                        tx.pre_concat(map),
                        FilterQuality::Bilinear,
                        1.,
                        Some(&mask),
                    );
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
                        if let Some(clip) = intersect(&mask, *rect_pt, tx) {
                            for r in tile_rects(*rect_pt, tile, [pix.width(), pix.height()]) {
                                image(surf, Some(pix), r, None, *opacity, tx, &clip);
                            }
                        }
                    }
                    (_, pix) => image(surf, pix, *rect_pt, *src_crop, *opacity, tx, &mask),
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
                    &mask,
                );
            }
            SceneOp::DrawText { runs, .. } => {
                let direct = direct_clip.filter(|_| {
                    clips.is_empty() && tx.kx == 0. && tx.ky == 0. && tx.sx == tx.sy && tx.sx > 0.
                });
                for run in runs {
                    text(surf, run, fonts, swash, tx, &mask, direct);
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
#[expect(
    clippy::type_complexity,
    reason = "Tuple mirrors effect_pixmap output without introducing a one-off struct"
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
) -> Option<(Pixmap, f32, Option<(Pixmap, [f32; 4])>)> {
    let [rx, ry, rw, rh] = rect_pt;
    if !(rw > 0. && rh > 0. && scale > 0.) {
        return None;
    }
    let s = scale.min(4096. / rw).min(4096. / rh);
    let pw = (rw * s).ceil().clamp(1., 4096.) as u32;
    let ph = (rh * s).ceil().clamp(1., 4096.) as u32;
    let mut layer = Pixmap::new(pw, ph)?;
    let mut full_mask = Mask::new(pw, ph)?;
    full_mask.data_mut().fill(255);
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
        full_mask,
        None,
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
    let scene = SlideScene::build(deck, slide_id, fonts)?;
    let mut pix = Pixmap::new(width_px, height_px)
        .ok_or_else(|| anyhow::anyhow!("Invalid slide raster dimensions"))?;
    let mut surface = PixelSurface::new(pix.data_mut(), width_px, height_px);
    // Standalone renders have no session epoch and may share a cache across decks.
    let mut hash = DefaultHasher::new();
    hash.write(deck.package().source_bytes());
    render_scene_to_surface(
        &scene,
        deck,
        hash.finish(),
        media,
        fonts,
        swash,
        &mut surface,
        [0., 0., width_px as f32, height_px as f32],
    );
    Ok(pix.take())
}
