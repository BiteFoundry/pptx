//! Slide-space interaction. Mouse motion only changes previews, never the package.
use super::{
    chrome, clipboard, input::InputOutcome, popovers, ActionId, DragKind, EditMode,
    InPlaceTextDraft, ResizeHandle, SnapGuide, StudioApp, StudioFrameView, StudioHit,
};
use crate::render::{MediaCache, SceneAffine, SceneOp, ShapeHitBounds, SlideScene};
use anyhow::{ensure, Context, Result};
use bitefoundry_pixel_ui::{PixelSurface, UiFontRole};
use bitefoundry_pptx::{
    shapes::Affine2D, PptxEdit, ShapeKind, ShapeNode, TextBody, TextParagraph, TextRun, Transform2D,
};
use bitefoundry_tui_mouse::HitMap;
use cosmic_text::{FontSystem, SwashCache};
use ratatui::{
    crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind},
    layout::{Position, Rect},
};
use std::collections::BTreeSet;
use tiny_skia::{PathBuilder, Point, Transform};

type Pt = [f32; 2];
const EMU: f32 = 12700.;
const STEM: f32 = 24.;
const HANDLES: [ResizeHandle; 8] = {
    use ResizeHandle::*;
    [NW, N, NE, E, SE, S, SW, W]
};

fn matrix([a, b, c, d, x, y]: SceneAffine) -> Transform {
    Transform::from_row(a, b, c, d, x, y)
}

fn map(tx: Transform, [x, y]: Pt) -> Pt {
    let mut p = Point::from_xy(x, y);
    tx.map_point(&mut p);
    [p.x, p.y]
}

fn contains(b: &ShapeHitBounds, p: Pt) -> bool {
    let Some(inv) = matrix(b.transform).invert() else {
        return false;
    };
    let [x, y] = map(inv, p);
    let [l, t, w, h] = b.local_rect_pt;
    (l..=l + w).contains(&x) && (t..=t + h).contains(&y)
}

pub fn hit_test_shape(scene: &SlideScene, pt: Pt) -> Option<u32> {
    scene
        .hit_bounds
        .iter()
        .rev()
        .find(|b| contains(b, pt))
        .map(|b| b.shape_id)
}

fn axes(h: ResizeHandle) -> Pt {
    use ResizeHandle::*;
    match h {
        NW => [-1., -1.],
        N => [0., -1.],
        NE => [1., -1.],
        E => [1., 0.],
        SE => [1., 1.],
        S => [0., 1.],
        SW => [-1., 1.],
        W => [-1., 0.],
    }
}

#[derive(Clone, Copy)]
struct Frame {
    tx: Transform,
    w: f32,
    h: f32,
}

impl Frame {
    fn new(x: &Transform2D) -> Self {
        let a = Affine2D::from_shape_xfrm(x);
        Self {
            tx: Transform::from_row(
                a.a as f32,
                a.b as f32,
                a.c as f32,
                a.d as f32,
                (a.tx / 12700.) as f32,
                (a.ty / 12700.) as f32,
            ),
            w: x.ext_cx as f32 / EMU,
            h: x.ext_cy as f32 / EMU,
        }
    }

    fn handle(self, handle: ResizeHandle) -> Pt {
        let [u, v] = axes(handle);
        map(self.tx, [(1. + u) * self.w / 2., (1. + v) * self.h / 2.])
    }

    fn rotation(self, scale: f32) -> Pt {
        map(self.tx, [self.w / 2., -STEM / scale])
    }

    fn bounds(self) -> Bounds {
        use ResizeHandle::*;
        let [a, b, c, d] = [NW, NE, SE, SW].map(|h| self.handle(h));
        Bounds::new(a, c).union(Bounds::new(b, d))
    }

    fn hit(self, [x, y]: Pt, scale: f32, radius: f32) -> Option<DragKind> {
        HANDLES
            .into_iter()
            .map(|h| (DragKind::Resize(h), self.handle(h)))
            .chain([(DragKind::Rotate, self.rotation(scale))])
            .map(|(kind, [u, v])| (kind, (x - u).hypot(y - v) * scale))
            .filter(|(_, d)| *d <= radius)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(kind, _)| kind)
    }
}

pub fn hit_test_handle(xfrm: &Transform2D, pt_pt: Pt, scale: f32) -> Option<DragKind> {
    Frame::new(xfrm).hit(pt_pt, scale, 7.)
}

#[derive(Clone, Copy)]
struct Bounds {
    lo: Pt,
    hi: Pt,
}

impl Bounds {
    fn new(a: Pt, b: Pt) -> Self {
        Self {
            lo: [a[0].min(b[0]), a[1].min(b[1])],
            hi: [a[0].max(b[0]), a[1].max(b[1])],
        }
    }

    fn union(self, b: Self) -> Self {
        Self {
            lo: Self::new(self.lo, b.lo).lo,
            hi: Self::new(self.hi, b.hi).hi,
        }
    }

    fn marks(self, axis: usize) -> [f32; 3] {
        let (a, b) = (self.lo[axis], self.hi[axis]);
        [a, (a + b) / 2., b]
    }
}

// Test the projections on both rectangles' axes, including rotated corners.
fn intersects(b: &ShapeHitBounds, r: Bounds) -> bool {
    let [x, y, w, h] = b.local_rect_pt;
    let tx = matrix(b.transform);
    let shape = [[x, y], [x + w, y], [x + w, y + h], [x, y + h]].map(|p| map(tx, p));
    let rect = [r.lo, [r.lo[0], r.hi[1]], r.hi, [r.hi[0], r.lo[1]]];
    [[1., 0.], [0., 1.], [-tx.ky, tx.sx], [-tx.sy, tx.kx]]
        .into_iter()
        .all(|[a, b]| {
            let span = |points: [Pt; 4]| {
                let p = points.map(|[x, y]| x * a + y * b);
                (
                    p.into_iter().fold(f32::INFINITY, f32::min),
                    p.into_iter().fold(f32::NEG_INFINITY, f32::max),
                )
            };
            let (l, h) = span(shape);
            let (s, t) = span(rect);
            h >= s && t >= l
        })
}

pub(super) fn transform(node: &ShapeNode) -> Option<Transform2D> {
    node.raw_xfrm.or(node.effective_xfrm)
}

pub(super) fn selection(app: &StudioApp) -> BTreeSet<u32> {
    if app.manip.selected_ids.is_empty() {
        app.ui.selected_shape_id.into_iter().collect()
    } else {
        app.manip.selected_ids.clone()
    }
}

pub(super) fn select(app: &mut StudioApp, ids: impl IntoIterator<Item = u32>) {
    app.manip.selected_ids = ids.into_iter().collect();
    app.ui.selected_shape_id = app
        .ui
        .selected_shape_id
        .filter(|id| app.manip.selected_ids.contains(id))
        .or_else(|| app.manip.selected_ids.last().copied());
}

fn apply(app: &mut StudioApp, edits: &[PptxEdit], ids: BTreeSet<u32>) -> Result<()> {
    let primary = app.ui.selected_shape_id;
    if !edits.is_empty() {
        app.apply_deck_edits(edits, None)?;
    }
    app.ui.selected_shape_id = primary;
    select(app, ids);
    Ok(())
}

fn slide_bounds(app: &StudioApp) -> Bounds {
    let size = &app.session.deck().summary().slide_size;
    Bounds::new(
        [0.; 2],
        [size.cx_emu as f32 / EMU, size.cy_emu as f32 / EMU],
    )
}

fn translate(mut x: Transform2D, [dx, dy]: Pt) -> Transform2D {
    x.off_x += (dx * EMU).round() as i64;
    x.off_y += (dy * EMU).round() as i64;
    x
}

fn resize(mut x: Transform2D, handle: ResizeHandle, delta: Pt, lock: bool) -> Transform2D {
    let Frame { tx, w, h } = Frame::new(&x);
    let [u, v] = axes(handle);
    let [dx, dy] = delta;
    // The orthogonal basis includes both flips. Keep the opposite anchor stationary.
    let mut width = w + u * (tx.sx * dx + tx.ky * dy);
    let mut height = h + v * (tx.kx * dx + tx.sy * dy);
    if lock && w > 0. && h > 0. {
        let factor = if u == 0. {
            height / h
        } else if v == 0. {
            width / w
        } else {
            (width * w + height * h) / (w * w + h * h)
        };
        let factor = factor.max(8. / w.min(h));
        (width, height) = (w * factor, h * factor);
    }
    let (dw, dh) = (width.max(8.) - w, height.max(8.) - h);
    x.ext_cx = ((w + dw) * EMU).round() as i64;
    x.ext_cy = ((h + dh) * EMU).round() as i64;
    translate(
        x,
        [
            (tx.sx * u * dw + tx.kx * v * dh - dw) / 2.,
            (tx.ky * u * dw + tx.sy * v * dh - dh) / 2.,
        ],
    )
}

fn snap(app: &mut StudioApp, shapes: &[ShapeNode], ids: &BTreeSet<u32>, delta: &mut Pt) {
    let slide = slide_bounds(app);
    let boxes = shapes
        .iter()
        .filter_map(|s| Some((s.id, Frame::new(&transform(s)?).bounds())));
    let Some(group) = boxes
        .clone()
        .filter(|(id, _)| ids.contains(id))
        .map(|(_, b)| b)
        .reduce(Bounds::union)
    else {
        return;
    };
    let targets =
        std::iter::once(slide).chain(boxes.filter(|(id, _)| !ids.contains(id)).map(|(_, b)| b));
    for (axis, d) in delta.iter_mut().enumerate() {
        let mut best = None;
        for target in targets.clone() {
            for pos in target.marks(axis) {
                for mark in group.marks(axis) {
                    let diff = pos - (mark + *d);
                    if diff.abs() <= 4.
                        && best.is_none_or(|(v, _): (f32, f32)| diff.abs() < v.abs())
                    {
                        best = Some((diff, pos));
                    }
                }
            }
        }
        if let Some((diff, pos_pt)) = best {
            *d += diff;
            app.manip.snap_guides.push(SnapGuide {
                vertical: axis == 0,
                pos_pt,
                start_pt: 0.,
                end_pt: slide.hi[1 - axis],
            });
        }
    }
}

fn drag(app: &mut StudioApp, kind: DragKind, p: Pt, shift: bool, release: bool) -> Result<()> {
    let slide_id = app.ui.selected_slide_id;
    let a = app.manip.anchor_pt;
    let mut ids = selection(app);
    app.manip.current_pt = p;
    app.manip.previews.clear();
    app.manip.snap_guides.clear();
    app.manip.live_angle_deg = None;
    if release {
        app.manip.drag = None;
    }
    if p == a {
        return Ok(());
    }
    app.clicks.reset();
    if kind == DragKind::Marquee && !release {
        return Ok(());
    }
    let shapes = app.session.deck().shapes(slide_id)?;
    if kind == DragKind::Marquee {
        let r = Bounds::new(a, p);
        let scene = app.ensure_scene(slide_id)?;
        for s in shapes {
            if scene
                .hit_bounds
                .iter()
                .any(|b| b.shape_id == s.id && intersects(b, r))
            {
                ids.insert(s.id);
            }
        }
        select(app, ids);
        return Ok(());
    }
    let mut delta = [p[0] - a[0], p[1] - a[1]];
    if kind == DragKind::Move {
        snap(app, &shapes, &ids, &mut delta);
    }
    for s in shapes.iter().filter(|s| ids.contains(&s.id)) {
        let Some(mut x) = transform(s) else { continue };
        match kind {
            DragKind::Move => x = translate(x, delta),
            DragKind::Resize(h) => x = resize(x, h, delta, shift),
            DragKind::Rotate => {
                let frame = Frame::new(&x);
                let [cx, cy] = map(frame.tx, [frame.w / 2., frame.h / 2.]);
                let angle = |[u, v]: Pt| (v - cy).atan2(u - cx).to_degrees();
                let mut deg = x.rot_60k as f32 / 60000. + angle(p) - angle(a);
                if shift {
                    deg = (deg / 15.).round() * 15.;
                }
                deg = deg.rem_euclid(360.);
                x.rot_60k = (deg * 60000.).round() as i32;
                app.manip.live_angle_deg = Some(deg);
            }
            DragKind::Marquee => unreachable!(),
        }
        app.manip.previews.insert(s.id, x);
    }
    if release {
        let edits = std::mem::take(&mut app.manip.previews)
            .into_iter()
            .map(|(shape_id, xfrm)| PptxEdit::MoveResizeRotateShape {
                slide_id,
                shape_id,
                xfrm,
            })
            .collect::<Vec<_>>();
        app.manip.snap_guides.clear();
        app.manip.live_angle_deg = None;
        apply(app, &edits, ids)?;
    }
    Ok(())
}

fn arrange(
    app: &StudioApp,
    action: ActionId,
    shapes: &[ShapeNode],
    ids: &BTreeSet<u32>,
) -> Result<Vec<PptxEdit>> {
    use ActionId::*;
    let slide_id = app.ui.selected_slide_id;
    let mut items = shapes
        .iter()
        .filter(|s| ids.contains(&s.id))
        .map(|s| {
            let x = transform(s).context("Missing shape bounds")?;
            Ok((s.id, x, Frame::new(&x).bounds()))
        })
        .collect::<Result<Vec<_>>>()?;
    let axis = usize::from(matches!(
        action,
        AlignTop | AlignMiddle | AlignBottom | DistributeV
    ));
    let edge = match action {
        AlignLeft | AlignTop => 0,
        AlignRight | AlignBottom => 2,
        _ => 1,
    };
    let mark = |b: Bounds| b.marks(axis)[edge];
    let (base, step) = if matches!(action, DistributeH | DistributeV) {
        ensure!(items.len() >= 3, "Select at least three shapes");
        items.sort_by(|a, b| mark(a.2).total_cmp(&mark(b.2)));
        let first = mark(items[0].2);
        let last = items.len() - 1;
        (first, (mark(items[last].2) - first) / last as f32)
    } else {
        let target = if items.len() == 1 {
            slide_bounds(app)
        } else {
            items
                .iter()
                .map(|i| i.2)
                .reduce(Bounds::union)
                .context("Select a shape")?
        };
        (mark(target), 0.)
    };
    Ok(items
        .into_iter()
        .enumerate()
        .filter_map(|(i, (shape_id, x, b))| {
            let mut d = [0.; 2];
            d[axis] = base + i as f32 * step - mark(b);
            let xfrm = translate(x, d);
            (xfrm != x).then_some(PptxEdit::MoveResizeRotateShape {
                slide_id,
                shape_id,
                xfrm,
            })
        })
        .collect())
}

fn reorder(
    slide_id: u32,
    action: ActionId,
    shapes: &[ShapeNode],
    ids: &BTreeSet<u32>,
) -> Vec<PptxEdit> {
    use ActionId::*;
    // Work inwards from the destination edge, preserving relative order in a selection.
    let front = matches!(action, BringForward | BringToFront);
    let mut floor = 0;
    let mut edits = vec![];
    for offset in 0..shapes.len() {
        let index = |n| if front { shapes.len() - 1 - n } else { n };
        let shape_id = shapes[index(offset)].id;
        if !ids.contains(&shape_id) {
            continue;
        }
        let limit = if matches!(action, BringToFront | SendToBack) {
            floor
        } else {
            offset.saturating_sub(1).max(floor)
        };
        floor = limit + 1;
        if offset != limit {
            edits.push(PptxEdit::ReorderShapeZ {
                slide_id,
                shape_id,
                index: index(limit),
            });
        }
    }
    edits
}

pub fn perform_action(app: &mut StudioApp, action: ActionId) -> Result<()> {
    use ActionId::*;
    if matches!(action, Copy | Cut | Paste) {
        return clipboard::perform_action(app, action);
    }
    let slide_id = app.current_slide_id().context("No slide selected")?;
    let mut ids = selection(app);
    ensure!(!ids.is_empty(), "Select a shape");
    let shapes = app.session.deck().shapes(slide_id)?;
    let edits = match action {
        GroupShapes => {
            ensure!(ids.len() >= 2, "Select at least two shapes");
            app.apply_deck_edits(
                &[PptxEdit::GroupShapes {
                    slide_id,
                    shape_ids: ids.iter().copied().collect(),
                }],
                None,
            )?;
            let after = app.session.deck().shapes(slide_id)?;
            select(
                app,
                after
                    .iter()
                    .filter(|s| !shapes.iter().any(|old| old.id == s.id))
                    .map(|s| s.id),
            );
            return Ok(());
        }
        UngroupShapes => {
            let mut edits = vec![];
            for shape in &shapes {
                if let ShapeKind::Group { children, .. } = &shape.kind {
                    if ids.remove(&shape.id) {
                        edits.push(PptxEdit::UngroupShapes {
                            slide_id,
                            shape_id: shape.id,
                        });
                        ids.extend(children.iter().map(|s| s.id));
                    }
                }
            }
            ensure!(!edits.is_empty(), "Select a group");
            edits
        }
        BringForward | SendBackward | BringToFront | SendToBack => {
            reorder(slide_id, action, &shapes, &ids)
        }
        AlignLeft | AlignCenter | AlignRight | AlignTop | AlignMiddle | AlignBottom
        | DistributeH | DistributeV => arrange(app, action, &shapes, &ids)?,
        _ => anyhow::bail!("Unsupported canvas command"),
    };
    apply(app, &edits, ids)
}

// Every offset in the editor, style map and shaped glyphs is a UTF-8 byte offset.
fn text_draft(shape_id: u32, body: &TextBody) -> InPlaceTextDraft {
    let mut d = InPlaceTextDraft {
        shape_id,
        ..Default::default()
    };
    for (i, p) in body.paragraphs.iter().enumerate() {
        if i > 0 {
            d.plain.push('\n');
        }
        d.paragraph_styles.push(p.style.clone());
        for r in &p.runs {
            d.run_boundaries.push((d.plain.len(), r.style.clone()));
            d.plain.push_str(&r.text);
        }
    }
    d
}

fn paragraph_at(body: &TextBody, mut at: usize) -> (usize, usize) {
    for (i, p) in body.paragraphs.iter().enumerate() {
        let n = p.runs.iter().map(|r| r.text.len()).sum::<usize>();
        if at <= n {
            return (i, at);
        }
        at -= n + 1;
    }
    (0, 0)
}

// Leave the prefix in place and split only the run containing the caret.
fn split_runs(p: &mut TextParagraph, mut at: usize) -> Vec<TextRun> {
    for (i, run) in p.runs.iter_mut().enumerate() {
        if at == 0 {
            return p.runs.split_off(i);
        }
        if at < run.text.len() {
            let tail = run.text.split_off(at);
            let mut right = run.clone();
            right.text = tail;
            let mut rest = p.runs.split_off(i + 1);
            rest.insert(0, right);
            return rest;
        }
        at -= run.text.len();
    }
    vec![]
}

fn splice_text(body: &mut TextBody, start: usize, end: usize, insert: &str) {
    if body.paragraphs.is_empty() {
        body.paragraphs.push(TextParagraph::default());
    }
    let (a, left) = paragraph_at(body, start);
    let (b, right) = paragraph_at(body, end);
    // The common case changes one existing run. Keep its exact metadata and
    // avoid introducing a new boundary for each preedit syllable.
    if a == b && !insert.contains('\n') {
        let mut offset = 0;
        for run in &mut body.paragraphs[a].runs {
            let limit = offset + run.text.len();
            if !run.line_break && left >= offset && right <= limit {
                run.text
                    .replace_range(left - offset..right - offset, insert);
                return;
            }
            offset = limit;
        }
    }
    let suffix = split_runs(&mut body.paragraphs[b], right);
    let p = &mut body.paragraphs[a];
    let removed = split_runs(p, left);
    let style = removed
        .first()
        .or_else(|| p.runs.last())
        .or_else(|| suffix.first())
        .cloned()
        .unwrap_or_default();
    let mut replacement = vec![p.clone()];
    for (i, line) in insert.split('\n').enumerate() {
        if i > 0 {
            replacement.push(TextParagraph {
                style: p.style.clone(),
                level: p.level,
                ..Default::default()
            });
        }
        let runs = &mut replacement[i].runs;
        if !line.is_empty() {
            if let Some(last) = runs.last_mut().filter(|r| {
                !r.line_break && r.style == style.style && r.hyperlink == style.hyperlink
            }) {
                last.text.push_str(line);
            } else {
                runs.push(TextRun {
                    text: line.into(),
                    style: style.style.clone(),
                    hyperlink: style.hyperlink.clone(),
                    ..Default::default()
                });
            }
        }
    }
    let last = replacement.last_mut().unwrap();
    last.runs.extend(suffix);
    if last.runs.is_empty() {
        last.runs.push(TextRun {
            style: style.style,
            ..Default::default()
        });
    }
    body.paragraphs.splice(a..=b, replacement);
}

fn refresh_text(app: &mut StudioApp, old_caret: usize) -> Result<()> {
    let d = app.manip.text_draft.as_ref().unwrap();
    if d.plain == app.draft {
        return Ok(());
    }
    let id = d.shape_id;
    let after = app.draft.floor_char_boundary(app.editor.caret);
    // Bound the common prefix by the caret to disambiguate repeated text.
    let start: usize = d.plain[..d.plain.floor_char_boundary(old_caret)]
        .chars()
        .zip(app.draft[..after].chars())
        .take_while(|(a, b)| a == b)
        .map(|(ch, _)| ch.len_utf8())
        .sum();
    let suffix: usize = d.plain[start..]
        .chars()
        .rev()
        .zip(app.draft[after..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(ch, _)| ch.len_utf8())
        .sum();
    let end = d.plain.len() - suffix;
    let target = app.inline_target.as_mut().unwrap();
    let body = &mut target.original;
    splice_text(
        body,
        start,
        end,
        &app.draft[start..app.draft.len() - suffix],
    );
    app.manip.text_draft = Some(text_draft(id, body));

    // Use exactly the slide renderer's shaping, wrapping and inheritance for live text.
    let deck = app.session.deck();
    let slide = target.slide_id;
    let mut shapes = deck.shapes(slide)?;
    fn replace(nodes: &mut [ShapeNode], id: u32, body: &TextBody) {
        for node in nodes {
            match &mut node.kind {
                ShapeKind::Shape { text, .. } if node.id == id => {
                    *text = Some(Box::new(body.clone()))
                }
                ShapeKind::Group { children, .. } => replace(children, id, body),
                _ => {}
            }
        }
    }
    replace(&mut shapes, id, body);
    let scene = SlideScene::from_parts(
        deck,
        slide,
        &mut app.fonts.fonts,
        &deck.slide_resolved(slide)?.slide,
        &shapes,
    )?;
    app.scene = Some((app.deck_epoch, slide, scene));
    Ok(())
}

#[derive(Clone, Copy)]
struct Cluster {
    start: usize,
    end: usize,
    x: f32,
    right: f32,
    top: f32,
    height: f32,
}

fn clusters(scene: &SlideScene, id: u32) -> Vec<Cluster> {
    let mut out = vec![];
    for op in &scene.ops {
        let SceneOp::DrawText { shape_id, runs, .. } = op else {
            continue;
        };
        if *shape_id != id {
            continue;
        }
        for r in runs {
            let Some(base) = r.glyphs.iter().map(|g| g.start).min() else {
                continue;
            };
            if r.source_byte_span.is_empty() {
                continue;
            }
            for group in r
                .glyphs
                .chunk_by(|a, b| a.start == b.start && a.end == b.end)
            {
                let g = &group[0];
                let offset = |n: usize| r.source_byte_span.start + (n - base);
                let x = r.baseline[0] + g.x;
                let right = x + group.iter().map(|g| g.w).sum::<f32>();
                let (x, right) = if g.level.is_rtl() {
                    (right, x)
                } else {
                    (x, right)
                };
                out.push(Cluster {
                    start: offset(g.start),
                    end: offset(g.end),
                    x,
                    right,
                    top: r.baseline[1] - r.size_pt * 0.85,
                    height: r.size_pt * 1.1,
                });
            }
        }
    }
    out
}

fn caret_at(scene: &SlideScene, id: u32, p: Pt) -> Option<usize> {
    let b = scene.hit_bounds.iter().find(|b| b.shape_id == id)?;
    let [x, y] = map(matrix(b.transform).invert()?, p);
    clusters(scene, id)
        .iter()
        .flat_map(|g| {
            let dy = (y - g.top - g.height / 2.).abs();
            [
                (g.start, (x - g.x).hypot(dy)),
                (g.end, (x - g.right).hypot(dy)),
            ]
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(at, _)| at)
}

fn owns(s: &ShapeNode, id: u32) -> bool {
    s.id == id
        || matches!(&s.kind, ShapeKind::Group { children, .. } if children.iter().any(|c| owns(c, id)))
}

pub(super) fn begin_text(app: &mut StudioApp, id: u32, click: Option<Pt>) -> Result<()> {
    let slide = app.ui.selected_slide_id;
    app.ui.selected_shape_id = Some(id);
    app.begin_inline(slide, ActionId::InsertTextBox)?;
    app.manip = Default::default();
    select(app, [id]);
    app.manip.text_draft = Some(text_draft(
        id,
        &app.inline_target.as_ref().unwrap().original,
    ));
    if let Some(p) = click {
        if let Some(at) = caret_at(app.ensure_scene(slide)?, id, p) {
            app.editor.caret = app.draft.floor_char_boundary(at);
        }
    }
    Ok(())
}

pub(super) fn finish_text(app: &mut StudioApp, commit: bool) -> Result<()> {
    let id = app.manip.text_draft.as_ref().unwrap().shape_id;
    app.editor.flush();
    let shapes = app.session.deck().shapes(app.ui.selected_slide_id)?;
    let parent = shapes
        .iter()
        .find(|s| owns(s, id))
        .context("Missing shape")?
        .id;
    if commit {
        refresh_text(app, app.editor.caret)?;
        let target = app.inline_target.as_ref().unwrap();
        let slide_id = target.slide_id;
        let old = super::selected_shape(shapes, id).context("Missing shape")?;
        let before = match old.kind {
            ShapeKind::Shape {
                text: Some(body), ..
            } => super::plain(&body),
            _ => String::new(),
        };
        if before != app.draft {
            let text = target.original.clone();
            app.apply_deck_edits(
                &[PptxEdit::SetText {
                    slide_id,
                    shape_id: id,
                    text,
                }],
                None,
            )?;
        }
    }
    app.cancel_inline_edit();
    select(app, [parent]);
    Ok(())
}

fn text_input(app: &mut StudioApp, event: &Event) -> Result<()> {
    use KeyCode::*;
    let old = app.editor.caret;
    let d = app.manip.text_draft.as_mut().unwrap();
    let anchor = d.selection.map_or(old, |(a, _)| a);
    let range = anchor.min(old)..anchor.max(old);
    let mut paste = None;
    let mut erase = false;
    match event {
        Event::Paste(s) => paste = Some(s.clone()),
        Event::Key(k) => {
            let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
            let shift = k.modifiers.contains(KeyModifiers::SHIFT);
            match k.code {
                Esc => return finish_text(app, false),
                Enter if shift => paste = Some("\n".into()),
                Enter => return finish_text(app, true),
                F(8) => {
                    app.perform_action(ActionId::ToggleLang);
                    return Ok(());
                }
                Char('a' | 'A') if ctrl => {
                    app.editor.flush();
                    app.editor.caret = app.draft.len();
                    d.selection = Some((0, app.editor.caret));
                    return Ok(());
                }
                Char('x' | 'X' | 'c' | 'C') if ctrl => {
                    if range.is_empty() {
                        return Ok(());
                    }
                    clipboard::copy_text(app.draft[range.clone()].into())?;
                    if matches!(k.code, Char('c' | 'C')) {
                        return Ok(());
                    }
                    erase = true;
                }
                Char('v' | 'V') if ctrl => {
                    let text = clipboard::paste_text();
                    ensure!(!text.is_empty(), "Clipboard is empty");
                    paste = Some(text);
                }
                Left | Right | Home | End | Up | Down => {
                    if matches!(k.code, Up | Down) {
                        app.editor.vertical(&app.draft, k.code == Down);
                    } else {
                        app.editor.edit(&mut app.draft, *k, true);
                    }
                    d.selection =
                        (shift && anchor != app.editor.caret).then_some((anchor, app.editor.caret));
                    return Ok(());
                }
                Delete | Backspace => erase = !range.is_empty(),
                Char(_) if !ctrl && !k.modifiers.contains(KeyModifiers::ALT) => {}
                _ => return Ok(()),
            }
        }
        _ => return Ok(()),
    }
    if !range.is_empty() {
        app.editor.flush();
        app.editor.caret = range.start;
        app.draft.replace_range(range, "");
        d.selection = None;
    }
    if let Some(s) = paste {
        app.editor.paste(&mut app.draft, &s, true);
    } else if let Event::Key(k) = event {
        if !erase {
            app.editor.edit(&mut app.draft, *k, true);
        }
    }
    refresh_text(app, anchor.min(old))
}

fn mouse(app: &mut StudioApp, m: MouseEvent) -> Result<bool> {
    use MouseButton::{Left, Right};
    use MouseEventKind::{Down, Drag, Up};
    let pos = Position::new(m.column, m.row);
    let hit = app.hits.hit(pos.x, pos.y);
    let shift = m.modifiers.contains(KeyModifiers::SHIFT);
    let (w, h) = app.ui.last_cell_px;
    let pixel = [
        (pos.x as f32 + 0.5) * w as f32,
        (pos.y as f32 + 0.5) * h as f32,
    ];
    let pt = app.viewport.px_to_pt(pixel);
    let slide = app.ui.selected_slide_id;
    if let Some(draft) = &app.manip.text_draft {
        if app.text_ui || !matches!(m.kind, Down(Left) | Drag(Left)) {
            return Ok(false);
        }
        let id = draft.shape_id;
        let anchor = draft.selection.map_or(app.editor.caret, |(a, _)| a);
        let scene = app.ensure_scene(slide)?;
        if m.kind == Down(Left)
            && (hit != Some(StudioHit::CanvasStage) || hit_test_shape(scene, pt) != Some(id))
        {
            finish_text(app, true)?;
            return Ok(true);
        }
        if let Some(at) = caret_at(scene, id, pt) {
            app.editor.flush();
            app.editor.caret = app.draft.floor_char_boundary(at);
            app.manip.text_draft.as_mut().unwrap().selection =
                (shift || m.kind == Drag(Left)).then_some((anchor, app.editor.caret));
        }
        return Ok(true);
    }
    if let Some(kind) = app.manip.drag {
        if matches!(m.kind, Drag(Left) | Up(Left)) {
            drag(app, kind, pt, shift, m.kind == Up(Left))?;
            return Ok(true);
        }
    }
    if !matches!(m.kind, Down(Left | Right))
        || !matches!(
            hit,
            Some(StudioHit::CanvasShape(_) | StudioHit::CanvasStage)
        )
    {
        return Ok(false);
    }
    let mut ids = selection(app);
    let mut active = app.ui.selected_shape_id;
    let double = app.clicks.record(pos).is_double();
    let shapes = app.session.deck().shapes(slide)?;
    let mut kind = None;
    let raw = match hit {
        Some(StudioHit::CanvasShape(id)) => Some(id),
        _ if app.text_ui => None,
        _ => {
            if ids.len() == 1 && m.kind == Down(Left) {
                if let Some(x) = shapes
                    .iter()
                    .find(|s| ids.contains(&s.id))
                    .and_then(transform)
                {
                    // A terminal reports cell centers, even for a click on a tiny square.
                    let radius = (w as f32).hypot(h as f32) / 2.;
                    kind = Frame::new(&x).hit(pt, app.viewport.scale_px_per_pt, radius.max(7.));
                }
            }
            if app.viewport.px_to_norm(pixel).is_some() {
                hit_test_shape(app.ensure_scene(slide)?, pt)
            } else {
                None
            }
        }
    };
    let id = raw.and_then(|child| shapes.iter().find(|s| owns(s, child)).map(|s| s.id));
    if kind.is_none() {
        if let Some(id) = id {
            if double && !shift && m.kind == Down(Left) && active == Some(id) {
                let target = raw.unwrap();
                if matches!(
                    super::selected_shape(shapes, target).map(|s| s.kind),
                    Some(ShapeKind::Shape { .. })
                ) {
                    begin_text(app, target, (!app.text_ui).then_some(pt))?;
                    return Ok(true);
                }
            }
            if shift && ids.remove(&id) {
                active = ids.last().copied();
            } else {
                if !shift && !ids.contains(&id) {
                    ids.clear();
                }
                ids.insert(id);
                active = Some(id);
                kind = Some(DragKind::Move);
            }
        } else {
            if !shift {
                ids.clear();
                active = None;
            }
            kind = Some(DragKind::Marquee);
        }
    }
    app.ui.selected_shape_id = active;
    app.manip = super::DirectManipState {
        selected_ids: ids,
        drag: if app.text_ui || m.kind == Down(Right) {
            None
        } else {
            kind
        },
        anchor_pt: pt,
        current_pt: pt,
        ..Default::default()
    };
    if m.kind == Down(Right) && active.is_some() {
        popovers::open(app)?;
    }
    Ok(true)
}

fn route(app: &mut StudioApp, event: &Event) -> Result<bool> {
    use KeyCode::*;
    match app.ui.edit_mode {
        EditMode::InlineText {
            shape_id: Some(id),
            is_notes: false,
            ..
        } => {
            if app.inline_target.is_none() {
                return popovers::handle(app, event);
            }
            // Shapes created via the ribbon already have the shared inline editor open.
            if app.manip.text_draft.is_none() {
                app.manip.text_draft = Some(text_draft(
                    id,
                    &app.inline_target.as_ref().unwrap().original,
                ));
            }
            // The shared Editor may also have received a paste from the text UI.
            refresh_text(app, app.editor.caret)?;
            if let Event::Mouse(m) = event {
                return mouse(app, *m);
            }
            text_input(app, event)?;
            return Ok(true);
        }
        EditMode::Normal => {}
        _ => return Ok(false),
    }
    match event {
        Event::Paste(s) => clipboard::paste_plain(app, s)?,
        Event::Mouse(m) => return mouse(app, *m),
        Event::Key(k) if !selection(app).is_empty() => match k.code {
            Enter | F(2) if !k.modifiers.contains(KeyModifiers::SHIFT) => {
                let id = app
                    .ui
                    .selected_shape_id
                    .or_else(|| selection(app).last().copied())
                    .unwrap();
                begin_text(app, id, None)?;
            }
            F(4) => popovers::open(app)?,
            Delete => {
                let slide_id = app.ui.selected_slide_id;
                let edits = selection(app)
                    .into_iter()
                    .map(|shape_id| PptxEdit::DeleteShape { slide_id, shape_id })
                    .collect::<Vec<_>>();
                app.apply_deck_edits(&edits, None)?;
            }
            _ => return Ok(false),
        },
        _ => return Ok(false),
    }
    Ok(true)
}

pub fn handle_event(app: &mut StudioApp, event: &Event) -> Option<InputOutcome> {
    match route(app, event) {
        Ok(false) => return None,
        Err(e) => app.toasts.error(e.to_string()),
        Ok(true) => {}
    }
    Some(InputOutcome::Base)
}

fn local(view: &StudioFrameView<'_>, pt: Pt) -> Pt {
    let [x, y] = view.viewport.pt_to_px(pt);
    let [l, t, ..] = view.viewport.canvas_px;
    [x - l, y - t]
}

fn polygon(corners: [Pt; 4]) -> Option<tiny_skia::Path> {
    let mut path = PathBuilder::new();
    path.move_to(corners[0][0], corners[0][1]);
    for [x, y] in &corners[1..] {
        path.line_to(*x, *y);
    }
    path.close();
    path.finish()
}

fn paint_text(
    view: &StudioFrameView<'_>,
    scene: &SlideScene,
    surf: &mut PixelSurface<'_>,
    draft: &InPlaceTextDraft,
) -> Option<(u16, u16)> {
    let b = scene
        .hit_bounds
        .iter()
        .find(|b| b.shape_id == draft.shape_id)?;
    let tx = matrix(b.transform);
    let project = |p| local(view, map(tx, p));
    let at = view.editor.caret;
    let glyphs = clusters(scene, draft.shape_id);
    if let Some((a, b)) = draft.selection {
        for g in glyphs
            .iter()
            .filter(|g| g.start < a.max(b) && g.end > a.min(b))
        {
            let (x, y, r, b) = (g.x, g.top, g.right, g.top + g.height);
            if let Some(path) = polygon([[x, y], [r, y], [r, b], [x, b]].map(project)) {
                surf.fill_path(&path, [54, 140, 255, 82]);
            }
        }
    }
    let (mut x, mut y, mut h) = (7.2, 3.6, 18.);
    if let Some(g) = glyphs
        .iter()
        .min_by_key(|g| (g.start.abs_diff(at).min(g.end.abs_diff(at)), g.start != at))
    {
        x = if at <= g.start { g.x } else { g.right };
        y = g.top;
        h = g.height;
        if at > g.end {
            let lines = view.draft[g.end..at].matches('\n').count();
            if lines > 0 {
                x = 7.2;
                y += h * lines as f32;
            }
        }
    }
    let p = map(tx, [x, y + h / 2.]);
    let px = view.viewport.pt_to_px(p);
    let cell = Position::new(
        (px[0] / view.cell_px.0 as f32) as u16,
        (px[1] / view.cell_px.1 as f32) as u16,
    );
    if !view.layout.canvas.contains(cell)
        || view.viewport.px_to_norm(px).is_none()
        || [
            view.layout.filmstrip_overlay,
            view.layout.right_drawer_overlay,
        ]
        .into_iter()
        .flatten()
        .any(|r| r.contains(cell))
        || scene
            .hit_bounds
            .iter()
            .any(|s| s.z_index > b.z_index && contains(s, p))
    {
        return None;
    }
    surf.draw_line(
        project([x, y]),
        project([x, y + h]),
        2.,
        view.palette.accent,
    );
    (tx.ky.abs() < 1e-5 && tx.kx.abs() < 1e-5).then_some((cell.x, cell.y))
}

fn paint_selection(view: &StudioFrameView<'_>, scene: &SlideScene, surf: &mut PixelSurface<'_>) {
    use ResizeHandle::*;
    let state = view.manip;
    let accent = view.palette.accent;
    let vp = view.viewport;
    let single = state.selected_ids.len() <= 1;
    for b in &scene.hit_bounds {
        if !state.selected_ids.contains(&b.shape_id)
            && Some(b.shape_id) != view.ui.selected_shape_id
        {
            continue;
        }
        let [_, _, w, h] = b.local_rect_pt;
        let original = Frame {
            tx: matrix(b.transform),
            w,
            h,
        };
        let preview = state.previews.get(&b.shape_id);
        let frame = preview.map(Frame::new).unwrap_or(original);
        let handle = |h| local(view, frame.handle(h));
        if let Some(outline) = polygon([NW, NE, SE, SW].map(handle)) {
            if preview.is_some() {
                surf.fill_path(&outline, [52, 139, 255, 32]);
            }
            surf.stroke_path(&outline, 1.5, accent);
        }
        if single && state.text_draft.is_none() {
            let center = local(view, frame.rotation(vp.scale_px_per_pt));
            surf.draw_line(handle(N), center, 1.5, accent);
            surf.fill_circle(center[0], center[1], 5., accent);
            surf.fill_circle(center[0], center[1], 3., [255; 4]);
            for h in HANDLES {
                let [x, y] = handle(h).map(f32::round);
                surf.fill_rect([x - 4., y - 4., 8., 8.], accent);
                surf.fill_rect([x - 2., y - 2., 4., 4.], [255; 4]);
            }
        }
    }
    for g in &state.snap_guides {
        let point = |v| {
            local(
                view,
                if g.vertical {
                    [g.pos_pt, v]
                } else {
                    [v, g.pos_pt]
                },
            )
        };
        let axis = usize::from(g.vertical);
        let mut start = point(g.start_pt);
        let end = point(g.end_pt)[axis].min(vp.canvas_px[axis + 2]);
        start[axis] = start[axis].max(0.);
        while start[axis] < end {
            let mut to = start;
            to[axis] = (start[axis] + 5.).min(end);
            surf.draw_line(start, to, 1.5, [235, 42, 166, 255]);
            start[axis] += 9.;
        }
    }
    if state.drag == Some(DragKind::Marquee) {
        let r = Bounds::new(local(view, state.anchor_pt), local(view, state.current_pt));
        let rect = [r.lo[0], r.lo[1], r.hi[0] - r.lo[0], r.hi[1] - r.lo[1]];
        surf.fill_rect(rect, [52, 139, 255, 44]);
        surf.stroke_rounded_rect(rect, 0., 1., accent);
    }
}

pub fn paint_canvas_stage(
    view: &StudioFrameView<'_>,
    scene: &SlideScene,
    media: &mut MediaCache,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    surf: &mut PixelSurface<'_>,
    hits: &mut HitMap<StudioHit>,
) -> Option<(u16, u16)> {
    if view.manip.text_draft.is_some() {
        // The in-place editor replaces the legacy inline strip over the slide.
        let ui = super::StudioUiState {
            edit_mode: EditMode::Normal,
            ..view.ui.clone()
        };
        let base = StudioFrameView {
            ui: &ui,
            deck_title: view.deck_title.clone(),
            active_notes: view.active_notes.clone(),
            active_layout_name: view.active_layout_name.clone(),
            toast: view.toast.clone(),
            preedit: view.preedit.clone(),
            styles: view.styles.clone(),
            ..*view
        };
        chrome::paint_canvas_stage(&base, scene, media, fonts, swash, surf, hits);
    } else {
        chrome::paint_canvas_stage(view, scene, media, fonts, swash, surf, hits);
    }
    let area = view.layout.canvas;
    if area.is_empty() {
        return None;
    }
    if !popovers::active(view) {
        paint_selection(view, scene, surf);
    }
    if let Some(draft) = &view.manip.text_draft {
        return paint_text(view, scene, surf, draft);
    }
    let mut slot = chrome::Slot {
        area,
        surf,
        fonts,
        swash,
        hits,
    };
    if let Some(angle) = view.manip.live_angle_deg {
        let [x, y] = view.viewport.pt_to_px(view.manip.current_pt);
        let (w, h) = (area.width.min(9), area.height.min(2));
        let col = (x / view.cell_px.0 as f32) as u16;
        let row = (y / view.cell_px.1 as f32) as u16;
        let pill = Rect::new(
            col.saturating_add(1).clamp(area.x, area.right() - w),
            row.clamp(area.y, area.bottom() - h),
            w,
            h,
        );
        slot.tile(view, pill, |bar| {
            bar.ctx
                .surf
                .fill_rounded_rect(bar.px(pill), 10., view.palette.surface_elevated);
            bar.center(
                pill,
                &format!("{angle:.1}°"),
                view.palette.ink,
                UiFontRole::Primary,
            );
        });
    }
    if popovers::active(view) {
        popovers::paint(view, &mut slot);
    }
    None
}
