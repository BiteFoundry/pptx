//! Slide-space interaction. Mouse motion only changes previews, never the package.
use super::{
    chrome, clipboard, input::InputOutcome, popovers, ActionId, DragKind, EditMode,
    InPlaceTextDraft, ResizeHandle, SnapGuide, StudioApp, StudioFrameView, StudioHit,
};
use crate::render::{
    MediaCache, PlaceholderGuide, SceneAffine, SceneOp, ShapeHitBounds, SlideScene,
};
use anyhow::{ensure, Context, Result};
use bitefoundry_pixel_ui::{PixelSurface, UiFontRole};
use bitefoundry_pptx::{
    shapes::Affine2D, GraphicFrameKind, PlaceholderRef, PptxEdit, ShapeKind, ShapeNode, SlideSize,
    TableData, TextBody, TextParagraph, TextRun, Transform2D,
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
    app.ui.table_cell = app.ui.table_cell.filter(|(id, _, _)| {
        app.manip.selected_ids.len() == 1 && app.manip.selected_ids.contains(id)
    });
    app.ui.selected_shape_id = app
        .ui
        .selected_shape_id
        .filter(|id| app.manip.selected_ids.contains(id))
        .or_else(|| app.manip.selected_ids.last().copied());
}

pub(super) fn apply(app: &mut StudioApp, edits: &[PptxEdit], ids: BTreeSet<u32>) -> Result<()> {
    let primary = app.ui.selected_shape_id;
    if !edits.is_empty() {
        app.apply_deck_edits(edits, None)?;
    }
    app.ui.selected_shape_id = primary;
    select(app, ids);
    Ok(())
}

// A nearest free rectangle touches either a center axis or an obstacle edge.
pub(super) fn free_placement(
    shapes: &[ShapeNode],
    slide_size: &SlideSize,
    w: i64,
    h: i64,
) -> Transform2D {
    let max_x = (slide_size.cx_emu - w).max(0);
    let max_y = (slide_size.cy_emu - h).max(0);
    let center = (max_x / 2, max_y / 2);
    let mut xs = BTreeSet::from([center.0, 0, max_x]);
    let mut ys = BTreeSet::from([center.1, 0, max_y]);
    let mut occupied = vec![];
    for t in shapes.iter().filter_map(transform) {
        let (left, top, right, bottom) = if t.rot_60k == 0 {
            (t.off_x, t.off_y, t.off_x + t.ext_cx, t.off_y + t.ext_cy)
        } else {
            let b = Frame::new(&t).bounds();
            let [left, top] = b.lo.map(|n| (n * EMU).floor() as i64);
            let [right, bottom] = b.hi.map(|n| (n * EMU).ceil() as i64);
            (left, top, right, bottom)
        };
        xs.extend([left - w, right]);
        ys.extend([top - h, bottom]);
        occupied.push((left, top, right, bottom));
    }
    let free = |&(x, y): &(i64, i64)| {
        occupied
            .iter()
            .all(|&(l, t, r, b)| x >= r || y >= b || x + w <= l || y + h <= t)
    };
    let (off_x, off_y) = if free(&center) {
        center
    } else {
        xs.into_iter()
            .filter(|x| (0..=max_x).contains(x))
            .flat_map(|x| ys.iter().map(move |&y| (x, y)))
            .filter(|&(_, y)| (0..=max_y).contains(&y))
            .filter(free)
            .min_by_key(|&(x, y)| i128::from(x - center.0).pow(2) + i128::from(y - center.1).pow(2))
            .unwrap_or(center)
    };
    Transform2D {
        off_x,
        off_y,
        ext_cx: w,
        ext_cy: h,
        ..Default::default()
    }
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
        if release && !shift && kind == DragKind::Move && ids.len() > 1 {
            select(app, app.ui.selected_shape_id);
        }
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
fn run_str(run: &TextRun) -> &str {
    if run.line_break {
        "\n"
    } else {
        &run.text
    }
}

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
            d.plain.push_str(run_str(r));
        }
    }
    d
}

pub(super) fn paragraph_at(body: &TextBody, mut at: usize) -> (usize, usize) {
    for (i, p) in body.paragraphs.iter().enumerate() {
        let n = p.runs.iter().map(|r| run_str(r).len()).sum::<usize>();
        if at <= n {
            return (i, at);
        }
        at -= n + 1;
    }
    (0, 0)
}

// Leave the prefix in place and split only the run containing the caret.
pub(super) fn split_runs(p: &mut TextParagraph, mut at: usize) -> Vec<TextRun> {
    for (i, run) in p.runs.iter_mut().enumerate() {
        if at == 0 {
            return p.runs.split_off(i);
        }
        if at < run_str(run).len() {
            let tail = run.text.split_off(at);
            let mut right = run.clone();
            right.text = tail;
            let mut rest = p.runs.split_off(i + 1);
            rest.insert(0, right);
            return rest;
        }
        at -= run_str(run).len();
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
            let limit = offset + run_str(run).len();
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
    let (Some(d), Some(_)) = (app.manip.text_draft.as_ref(), app.inline_target.as_ref()) else {
        return Ok(());
    };
    if d.plain == app.draft {
        return Ok(());
    }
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
    let insert = app.draft[start..app.draft.len() - suffix].to_owned();
    update_working(app, |body| splice_text(body, start, end, &insert))
}

type Cell = (u32, usize, usize);

#[derive(Clone)]
struct Working {
    owner: usize,
    body: TextBody,
    guide: Option<PlaceholderGuide>,
}

impl Working {
    fn check_owner(&self, app: &StudioApp) -> Result<()> {
        // The immutable package buffer survives moves of StudioApp during an edit.
        ensure!(
            self.owner == app.session.deck().package().source_bytes().as_ptr().addr(),
            "The active document changed. Reopen the text editor."
        );
        Ok(())
    }
}

// One active editor on the Studio event loop, like the native clipboard.
// The shared InPlaceTextDraft holds the byte/style map used by both renderers.
thread_local! {
    static WORKING: std::cell::RefCell<Option<Working>> = const { std::cell::RefCell::new(None) };
}

fn placeholder(guide: &PlaceholderGuide, body: TextBody) -> ShapeNode {
    ShapeNode {
        id: 0,
        name: guide.kind.clone(),
        alt_title: None,
        alt_desc: None,
        placeholder: Some(PlaceholderRef {
            kind: guide.kind.clone(),
            idx: guide.idx,
        }),
        raw_xfrm: None,
        effective_xfrm: None,
        xml_span: Default::default(),
        kind: ShapeKind::Shape {
            geom: None,
            fill: bitefoundry_pptx::FillSpec::None,
            line: None,
            shadow: None,
            text: Some(Box::new(body)),
        },
    }
}

fn table(app: &StudioApp, id: u32) -> Result<TableData> {
    let shapes = app.session.deck().shapes(app.ui.selected_slide_id)?;
    let Some(ShapeKind::GraphicFrame(GraphicFrameKind::Table(t))) =
        super::selected_shape(shapes, id).map(|s| s.kind)
    else {
        anyhow::bail!("Select a table")
    };
    Ok(t)
}

fn preview(app: &mut StudioApp, id: u32, working: &Working) -> Result<()> {
    fn replace(nodes: &mut [ShapeNode], id: u32, body: &TextBody, cell: Option<Cell>) {
        for node in nodes {
            match &mut node.kind {
                ShapeKind::Shape { text, .. } if node.id == id => {
                    *text = Some(Box::new(body.clone()))
                }
                ShapeKind::GraphicFrame(GraphicFrameKind::Table(t)) if node.id == id => {
                    if let Some((_, r, c)) = cell {
                        t.rows[r].cells[c].text.clone_from(body);
                    }
                }
                ShapeKind::Group { children, .. } => replace(children, id, body, cell),
                _ => {}
            }
        }
    }
    let deck = app.session.deck();
    let slide = app.ui.selected_slide_id;
    let mut shapes = deck.shapes(slide)?;
    let mut inherit = deck.slide_resolved(slide)?.slide;
    if let Some(g) = &working.guide {
        let mut node = placeholder(g, working.body.clone());
        let slot = deck
            .layouts()
            .iter()
            .find(|l| Some(&l.part_path) == inherit.layout_part.as_ref())
            .and_then(|l| {
                l.placeholders
                    .iter()
                    .find(|s| Some(&s.placeholder) == node.placeholder.as_ref())
            })
            .context("Missing layout placeholder")?;
        let mut info = slot.clone();
        info.shape_id = id;
        info.layout = node.placeholder.clone();
        node.id = id;
        node.effective_xfrm = slot.effective_xfrm.or(slot.raw_xfrm);
        inherit.placeholders.push(info);
        shapes.push(node);
    } else {
        replace(&mut shapes, id, &working.body, app.ui.table_cell);
    }
    let scene = SlideScene::from_parts(deck, slide, &mut app.fonts.fonts, &inherit, &shapes)?;
    app.scene = Some((app.deck_epoch, slide, scene));
    Ok(())
}

pub(super) fn update_working(
    app: &mut StudioApp,
    change: impl FnOnce(&mut TextBody),
) -> Result<()> {
    let Some(d) = app.manip.text_draft.as_ref() else {
        return Ok(());
    };
    let id = d.shape_id;
    let selection = d.selection;
    WORKING.with_borrow_mut(|state| {
        let Some(working) = state else { return Ok(()) };
        working.check_owner(app)?;
        change(&mut working.body);
        let mut next = text_draft(id, &working.body);
        next.selection = selection;
        app.manip.text_draft = Some(next);
        preview(app, id, working)
    })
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

fn inside([l, t, w, h]: [f32; 4], [x, y]: Pt) -> bool {
    (l..l + w).contains(&x) && (t..t + h).contains(&y)
}

fn cell_rect(scene: &SlideScene, cell: Option<Cell>) -> Option<[f32; 4]> {
    let key = cell?;
    scene
        .table_cells
        .iter()
        .find(|c| (c.shape_id, c.row, c.col) == key)
        .map(|c| c.rect_pt)
}

fn clusters(scene: &SlideScene, id: u32, cell: Option<Cell>) -> Vec<Cluster> {
    let mut out = vec![];
    let rect = cell_rect(scene, cell);
    for op in &scene.ops {
        let SceneOp::DrawText {
            shape_id,
            runs,
            box_pt,
        } = op
        else {
            continue;
        };
        if *shape_id != id || rect.is_some_and(|r| !inside(r, [box_pt[0], box_pt[1]])) {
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

fn caret_at(scene: &SlideScene, id: u32, cell: Option<Cell>, p: Pt) -> Option<usize> {
    let b = scene.hit_bounds.iter().find(|b| b.shape_id == id)?;
    let [x, y] = map(matrix(b.transform).invert()?, p);
    clusters(scene, id, cell)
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

fn start_draft(app: &mut StudioApp, id: u32, guide: Option<PlaceholderGuide>) -> Result<()> {
    let Some(target) = &app.inline_target else {
        return Ok(());
    };
    let d = text_draft(id, &target.original);
    if app.draft == super::plain(&target.original) && d.plain != app.draft {
        app.draft.clone_from(&d.plain);
        app.editor.caret = app.draft.len();
    }
    let working = Working {
        owner: app.session.deck().package().source_bytes().as_ptr().addr(),
        body: target.original.clone(),
        guide,
    };
    app.manip = Default::default();
    if working.guide.is_some() {
        preview(app, id, &working)?;
    } else {
        select(app, [id]);
    }
    app.manip.text_draft = Some(d);
    WORKING.set(Some(working));
    Ok(())
}

fn begin_special(
    app: &mut StudioApp,
    id: u32,
    original: TextBody,
    guide: Option<PlaceholderGuide>,
) -> Result<()> {
    let action = ActionId::InsertTextBox;
    app.begin_input(
        EditMode::InlineText {
            shape_id: Some(id),
            is_notes: false,
            label: action.label(app.ui.ko).into(),
        },
        text_draft(id, &original).plain,
    );
    app.inline_target = Some(super::InlineTarget {
        slide_id: app.ui.selected_slide_id,
        action,
        original,
    });
    start_draft(app, id, guide)
}

/// Default text for the Insert gallery's roundRect preset.
#[allow(dead_code)] // Used when constructing AddShape in Studio wiring.
pub(super) fn rounded_text() -> TextBody {
    let mut body = super::text_body("", false);
    body.props.anchor = Some(bitefoundry_pptx::TextAnchor::Center);
    body.props.left_inset = Some(12 * 12700);
    body.props.right_inset = body.props.left_inset;
    let p = &mut body.paragraphs[0];
    p.style.align = Some(bitefoundry_pptx::TextAlign::Center);
    p.runs[0].style.fill = Some(super::solid([255; 3]));
    body
}

pub(super) fn begin_placeholder(app: &mut StudioApp, guide: &PlaceholderGuide) -> Result<()> {
    let slide = app.ui.selected_slide_id;
    let scene = app.ensure_scene(slide)?;
    let id = (1..)
        .find(|id| !scene.hit_bounds.iter().any(|b| b.shape_id == *id))
        .context("Missing preview ID")?;
    select(app, []);
    begin_special(app, id, TextBody::default(), Some(guide.clone()))
}

pub(super) fn begin_text(app: &mut StudioApp, id: u32, click: Option<Pt>) -> Result<()> {
    let slide = app.ui.selected_slide_id;
    let cell = app.ui.table_cell.filter(|c| c.0 == id);
    if let Some((_, r, c)) = cell {
        let t = table(app, id)?;
        let body = t
            .rows
            .get(r)
            .and_then(|row| row.cells.get(c))
            .context("Missing table cell")?
            .text
            .clone();
        begin_special(app, id, body, None)?;
    } else {
        app.ui.selected_shape_id = Some(id);
        app.begin_inline(slide, ActionId::InsertTextBox)?;
        start_draft(app, id, None)?;
    }
    if let Some(p) = click {
        if let Some(at) = caret_at(app.ensure_scene(slide)?, id, cell, p) {
            app.editor.caret = app.draft.floor_char_boundary(at);
        }
    }
    Ok(())
}

#[allow(dead_code)] // InsertTextBox entry point for Studio wiring.
pub(super) fn begin_new_textbox(app: &mut StudioApp, slide_id: u32, shape_id: u32) -> Result<()> {
    if slide_id != app.ui.selected_slide_id {
        app.select_slide(slide_id);
    }
    app.ui.table_cell = None;
    begin_text(app, shape_id, None)?;
    app.draft.clear();
    app.editor.caret = 0;
    refresh_text(app, 0)
}

pub(super) fn finish_text(app: &mut StudioApp, commit: bool) -> Result<()> {
    let Some(id) = app.manip.text_draft.as_ref().map(|d| d.shape_id) else {
        return Ok(());
    };
    app.editor.flush();
    if commit {
        refresh_text(app, app.editor.caret)?;
    }
    let Some(target) = &app.inline_target else {
        return Ok(());
    };
    let Some(working) = WORKING.with_borrow(Clone::clone) else {
        return Ok(());
    };
    working.check_owner(app)?;
    let Working { body, guide, .. } = working;
    let slide_id = target.slide_id;
    let mut parent = None;
    if let Some(g) = guide {
        if commit && !app.draft.trim().is_empty() {
            app.apply_deck_edits(
                &[PptxEdit::AddShape {
                    slide_id,
                    shape: Box::new(placeholder(&g, body)),
                }],
                None,
            )?;
            parent = app.session.deck().shapes(slide_id)?.last().map(|s| s.id);
        }
    } else {
        parent = app
            .session
            .deck()
            .shapes(slide_id)?
            .iter()
            .find(|s| owns(s, id))
            .map(|s| s.id);
        if commit && target.original != body {
            let edit = if let Some((_, r, c)) = app.ui.table_cell {
                let mut table = table(app, id)?;
                table.rows[r].cells[c].text = body;
                PptxEdit::SetTable {
                    slide_id,
                    shape_id: Some(id),
                    xfrm: None,
                    table,
                }
            } else {
                PptxEdit::SetText {
                    slide_id,
                    shape_id: id,
                    text: body,
                }
            };
            app.apply_deck_edits(&[edit], None)?;
        }
    }
    WORKING.set(None);
    app.cancel_inline_edit();
    select(app, parent);
    Ok(())
}

fn advance_cell(app: &mut StudioApp, back: bool) -> Result<()> {
    let Some((id, r, c)) = app.ui.table_cell else {
        return Ok(());
    };
    let t = table(app, id)?;
    let cells: Vec<_> = t
        .rows
        .iter()
        .enumerate()
        .flat_map(|(i, row)| {
            row.cells
                .iter()
                .enumerate()
                .filter(|(_, cell)| !cell.h_merge && !cell.v_merge)
                .map(move |(j, _)| (id, i, j))
        })
        .collect();
    let at = cells
        .iter()
        .position(|&v| v == (id, r, c))
        .context("Missing active cell")?;
    finish_text(app, true)?;
    app.ui.table_cell = Some(cells[cycle(at, cells.len(), back)]);
    begin_text(app, id, None)
}

fn cycle(i: usize, n: usize, back: bool) -> usize {
    if back {
        (i + n - 1) % n
    } else {
        (i + 1) % n
    }
}

fn vertical(app: &mut StudioApp, id: u32, down: bool) -> Result<()> {
    app.editor.flush();
    let at = app.editor.caret;
    let cell = app.ui.table_cell;
    let glyphs = clusters(app.ensure_scene(app.ui.selected_slide_id)?, id, cell);
    let Some(here) = nearest(&glyphs, at) else {
        return Ok(());
    };
    let x = if at <= here.start { here.x } else { here.right };
    let line = |g: &Cluster| g.top + g.height * (0.85 / 1.1);
    if let Some((pos, _, _)) = glyphs
        .iter()
        .filter_map(|g| {
            let dy = (line(g) - line(here)) * if down { 1. } else { -1. };
            (dy > 0.5).then_some((g, dy))
        })
        .flat_map(|(g, dy)| {
            [
                (g.start, dy, (g.x - x).abs()),
                (g.end, dy, (g.right - x).abs()),
            ]
        })
        .min_by(|a, b| a.1.total_cmp(&b.1).then(a.2.total_cmp(&b.2)))
    {
        app.editor.caret = app.draft.floor_char_boundary(pos);
    }
    Ok(())
}

fn nearest(glyphs: &[Cluster], at: usize) -> Option<&Cluster> {
    glyphs
        .iter()
        .min_by_key(|g| (g.start.abs_diff(at).min(g.end.abs_diff(at)), g.start != at))
}

fn text_input(app: &mut StudioApp, event: &Event) -> Result<()> {
    use KeyCode::*;
    let old = app.editor.caret;
    let Some(d) = app.manip.text_draft.as_mut() else {
        return Ok(());
    };
    let id = d.shape_id;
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
                Esc => return finish_text(app, app.ui.table_cell.is_none()),
                Enter if ctrl || app.ui.table_cell.is_some() => return finish_text(app, true),
                Enter => paste = Some("\n".into()),
                Tab | BackTab if app.ui.table_cell.is_some() => {
                    return advance_cell(app, shift || k.code == BackTab)
                }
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
                        vertical(app, id, k.code == Down)?;
                    } else {
                        app.editor.edit(&mut app.draft, *k, true);
                    }
                    if let Some(d) = &mut app.manip.text_draft {
                        d.selection = (shift && anchor != app.editor.caret)
                            .then_some((anchor, app.editor.caret));
                    }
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

fn hit_cell(scene: &SlideScene, id: u32, pt: Pt) -> Option<Cell> {
    scene.table_cells.iter().find_map(|c| {
        if c.shape_id != id {
            return None;
        }
        let point = map(matrix(c.transform).invert()?, pt);
        inside(c.rect_pt, point).then_some((id, c.row, c.col))
    })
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
        if !matches!(m.kind, Down(Left | Right) | Drag(Left)) {
            return Ok(false);
        }
        let id = draft.shape_id;
        let anchor = draft.selection.map_or(app.editor.caret, |(a, _)| a);
        let cell = app.ui.table_cell;
        let scene = app.ensure_scene(slide)?;
        let same = match hit {
            Some(StudioHit::CanvasShape(other)) => other == id && cell.is_none(),
            Some(StudioHit::TableCell(i, r, c)) => cell == Some((i, r, c)),
            Some(StudioHit::CanvasStage | StudioHit::Placeholder(_)) => {
                hit_test_shape(scene, pt) == Some(id) && hit_cell(scene, id, pt) == cell
            }
            _ => false,
        };
        if m.kind == Down(Right) || (m.kind == Down(Left) && !same) {
            finish_text(app, true)?;
        } else {
            if let Some(at) = caret_at(scene, id, cell, pt) {
                app.editor.flush();
                app.editor.caret = app.draft.floor_char_boundary(at);
                if let Some(d) = &mut app.manip.text_draft {
                    d.selection =
                        (shift || m.kind == Drag(Left)).then_some((anchor, app.editor.caret));
                }
            }
            return Ok(true);
        }
    }
    if let Some(kind) = app.manip.drag {
        if matches!(m.kind, Drag(Left) | Up(Left)) {
            drag(app, kind, pt, shift, m.kind == Up(Left))?;
            return Ok(true);
        }
    }
    if m.kind == Down(Right) {
        if let Some(StudioHit::FilmstripSlide(id)) = hit {
            app.select_slide(id);
            app.ui.table_cell = None;
            app.ui.active_popover = Some(super::RibbonPopover::ContextMenu {
                x: m.column,
                y: m.row,
                slide_index: Some(app.current_slide_index()),
            });
            return Ok(true);
        }
    }
    if !matches!(m.kind, Down(Left | Right))
        || !matches!(
            hit,
            Some(
                StudioHit::CanvasShape(_)
                    | StudioHit::CanvasStage
                    | StudioHit::Placeholder(_)
                    | StudioHit::TableCell(..)
            )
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
        Some(StudioHit::CanvasShape(id) | StudioHit::TableCell(id, ..)) => Some(id),
        Some(StudioHit::Placeholder(i)) if m.kind == Down(Left) => {
            let guide = app
                .ensure_scene(slide)?
                .placeholder_guides
                .get(i)
                .context("Missing placeholder")?
                .clone();
            begin_placeholder(app, &guide)?;
            return Ok(true);
        }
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
                let scene = app.ensure_scene(slide)?;
                let raw = hit_test_shape(scene, pt);
                if raw.is_none() && kind.is_none() && m.kind == Down(Left) && !shift {
                    if let Some(g) = scene
                        .placeholder_guides
                        .iter()
                        .rev()
                        .find(|g| inside(g.rect_pt, pt))
                        .cloned()
                    {
                        begin_placeholder(app, &g)?;
                        return Ok(true);
                    }
                }
                raw
            } else {
                None
            }
        }
    };
    let id = raw.and_then(|child| shapes.iter().find(|s| owns(s, child)).map(|s| s.id));
    let previous = app.ui.table_cell;
    app.ui.table_cell = match (hit, raw) {
        (Some(StudioHit::TableCell(i, r, c)), _) => Some((i, r, c)),
        (_, Some(i)) if !app.text_ui && kind.is_none() && !shift => {
            hit_cell(app.ensure_scene(slide)?, i, pt)
        }
        _ => None,
    };
    if m.kind == Down(Right) {
        if let Some(id) = id {
            if !ids.contains(&id) {
                select(app, [id]);
            }
            app.ui.selected_shape_id = Some(id);
            app.ui.active_popover = Some(super::RibbonPopover::ContextMenu {
                x: m.column,
                y: m.row,
                slide_index: None,
            });
            app.clicks.reset();
            return Ok(true);
        }
        return Ok(false);
    }
    if kind.is_none() {
        if let Some(id) = id {
            if double && !shift && ids.len() == 1 && active == Some(id) {
                let target = raw.unwrap();
                if (app.ui.table_cell.is_some() && app.ui.table_cell == previous)
                    || matches!(
                        super::selected_shape(shapes, target).map(|s| s.kind),
                        Some(ShapeKind::Shape { .. })
                    )
                {
                    begin_text(app, target, (!app.text_ui).then_some(pt))?;
                    return Ok(true);
                }
            }
            if shift && ids.remove(&id) {
                active = ids.last().copied();
            } else {
                if !shift && (app.text_ui || !ids.contains(&id)) {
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
        drag: if app.text_ui { None } else { kind },
        anchor_pt: pt,
        current_pt: pt,
        ..Default::default()
    };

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
                start_draft(app, id, None)?;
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
        Event::Key(k)
            if k.modifiers.contains(KeyModifiers::CONTROL) && matches!(k.code, Char('a' | 'A')) =>
        {
            let shapes = app.session.deck().shapes(app.ui.selected_slide_id)?;
            select(app, shapes.iter().map(|s| s.id));
        }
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
            Char('d' | 'D') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                clipboard::duplicate(app)?
            }
            Tab | BackTab => {
                let shapes = app.session.deck().shapes(app.ui.selected_slide_id)?;
                if let Some(i) = shapes
                    .iter()
                    .position(|s| Some(s.id) == app.ui.selected_shape_id)
                {
                    let back = k.code == BackTab || k.modifiers.contains(KeyModifiers::SHIFT);
                    app.ui.table_cell = None;
                    select(app, [shapes[cycle(i, shapes.len(), back)].id]);
                }
            }
            Left | Right | Up | Down
                if !k
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) =>
            {
                let step = if k.modifiers.contains(KeyModifiers::SHIFT) {
                    1.
                } else {
                    4.
                };
                let delta = match k.code {
                    Left => [-step, 0.],
                    Right => [step, 0.],
                    Up => [0., -step],
                    _ => [0., step],
                };
                let slide_id = app.ui.selected_slide_id;
                let ids = selection(app);
                let edits = app
                    .session
                    .deck()
                    .shapes(slide_id)?
                    .iter()
                    .filter(|s| ids.contains(&s.id))
                    .filter_map(|s| {
                        Some(PptxEdit::MoveResizeRotateShape {
                            slide_id,
                            shape_id: s.id,
                            xfrm: translate(transform(s)?, delta),
                        })
                    })
                    .collect::<Vec<_>>();
                apply(app, &edits, ids)?;
            }
            Delete => {
                let slide_id = app.ui.selected_slide_id;
                let edits = selection(app)
                    .into_iter()
                    .map(|shape_id| PptxEdit::DeleteShape { slide_id, shape_id })
                    .collect::<Vec<_>>();
                app.apply_deck_edits(&edits, None)?;
                app.ui.table_cell = None;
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
    let at = view
        .draft
        .floor_char_boundary(view.editor.caret.min(view.draft.len()));
    let glyphs = clusters(scene, draft.shape_id, view.ui.table_cell);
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
    let [left, top, ..] = cell_rect(scene, view.ui.table_cell).unwrap_or(b.local_rect_pt);
    let (mut x, mut y, mut h) = (left + 7.2, top + 3.6, 18.);
    if let Some(g) = nearest(&glyphs, at) {
        x = if at <= g.start { g.x } else { g.right };
        y = g.top;
        h = g.height;
        if at > g.end {
            let start = view.draft.floor_char_boundary(g.end.min(view.draft.len()));
            let lines = view
                .draft
                .get(start..at)
                .unwrap_or_default()
                .matches('\n')
                .count();
            if lines > 0 {
                x = left + 7.2;
                y += h * lines as f32;
            }
        }
    } else {
        y += h * view.draft[..at].matches('\n').count() as f32;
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
            && !state
                .text_draft
                .as_ref()
                .is_some_and(|d| d.shape_id == b.shape_id)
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
    if let Some((id, r, c)) = view
        .ui
        .table_cell
        .filter(|v| Some(v.0) == view.ui.selected_shape_id)
    {
        if let Some(cell) = scene
            .table_cells
            .iter()
            .find(|v| (v.shape_id, v.row, v.col) == (id, r, c))
        {
            let [x, y, w, h] = cell.rect_pt;
            let corners = [[x, y], [x + w, y], [x + w, y + h], [x, y + h]]
                .map(|p| local(view, map(matrix(cell.transform), p)));
            if let Some(path) = polygon(corners) {
                surf.stroke_path(&path, 2.5, accent);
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

fn paint_guides(view: &StudioFrameView<'_>, scene: &SlideScene, slot: &mut chrome::Slot<'_, '_>) {
    use cosmic_text::{Attrs, Buffer, Metrics, Shaping};
    if scene.placeholder_guides.is_empty() {
        return;
    }
    let color = [99, 112, 130, 220];
    let obstacles = scene
        .hit_bounds
        .iter()
        .map(|s| {
            let [_, _, w, h] = s.local_rect_pt;
            let rect = Frame {
                tx: matrix(s.transform),
                w,
                h,
            }
            .bounds();
            Bounds::new(local(view, rect.lo), local(view, rect.hi))
        })
        .collect::<Vec<_>>();
    let covered = |[x, y, w, h]: [f32; 4]| {
        obstacles
            .iter()
            .any(|s| x < s.hi[0] && x + w > s.lo[0] && y < s.hi[1] && y + h > s.lo[1])
    };
    for guide in &scene.placeholder_guides {
        let [x, y, w, h] = guide.rect_pt;
        let [l, t] = local(view, [x, y]).map(f32::round);
        let [r, b] = local(view, [x + w, y + h]).map(f32::round);
        for (start, end, vertical) in [(l, r, false), (t, b, true)] {
            let mut pos = start.max(0.);
            let limit = end.min(view.viewport.canvas_px[2 + usize::from(vertical)]);
            while pos < limit {
                let length = (limit - pos).min(6.);
                for edge in if vertical { [l, r] } else { [t, b] } {
                    let dash = if vertical {
                        [edge, pos, 1., length]
                    } else {
                        [pos, edge, length, 1.]
                    };
                    if !covered(dash) {
                        slot.surf.fill_rect(dash, color);
                    }
                }
                pos += 10.;
            }
        }
        let prompt = match (guide.kind.as_str(), view.ui.ko) {
            ("title" | "ctrTitle", false) => "Click to add title",
            ("title" | "ctrTitle", true) => "제목을 입력하십시오",
            ("subTitle", false) => "Click to add subtitle",
            ("subTitle", true) => "부제목을 입력하십시오",
            (_, false) => "Click to add text",
            (_, true) => "텍스트를 입력하십시오",
        };
        // Blend onto the slide itself: the UI text rasterizer expects opaque pixels.
        let size = (view.cell_px.1 as f32 * 0.95).min((b - t) * 0.75);
        if size <= 0. {
            continue;
        }
        let height = size * 1.2;
        let mut buffer = Buffer::new_empty(Metrics::new(size, height));
        buffer.set_text(prompt, &Attrs::new(), Shaping::Advanced, None);
        buffer.shape_until_scroll(slot.fonts, false);
        let Some(run) = buffer.layout_runs().next() else {
            continue;
        };
        let left = (l + r - run.line_w) / 2.;
        let mid = (t + b - height) / 2.;
        let Some((left, top)) = [
            (left, mid),
            (l + 10., mid),
            (r - run.line_w - 10., mid),
            (left, t + 2.),
            (left, b - height - 2.),
        ]
        .into_iter()
        .find(|&(x, y)| !covered([x, y, run.line_w, height])) else {
            continue;
        };
        let origin = [left, top + run.line_y].map(f64::from);
        for g in run.glyphs {
            let glyph = bitefoundry_pixel_ui::snapped_glyph(g, origin, 1.);
            if let Some(img) = slot.swash.get_image(slot.fonts, glyph.cache_key) {
                slot.surf.blend_glyph_image(
                    slot.fonts,
                    &glyph,
                    img,
                    color,
                    false,
                    [l, t, r, b].map(|n| n as i32),
                );
            }
        }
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
    if view.manip.text_draft.is_some() || popovers::active(view) {
        // Both editors paint their own caret in place of the legacy strip.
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
        paint_guides(
            view,
            scene,
            &mut chrome::Slot {
                area,
                surf,
                fonts,
                swash,
                hits,
            },
        );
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
        return popovers::paint(view, &mut slot);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::super::{
        format_drawer::{apply_shape_format, apply_text_format, ShapeFormatPatch, TextFormatPatch},
        DrawerKind, SlideViewport,
    };
    use super::*;
    use ratatui::crossterm::event::{
        KeyCode::*,
        KeyEvent,
        MouseButton::Left as Primary,
        MouseEventKind::{Down as Press, Up as Release},
    };

    fn workspace() -> Result<StudioApp> {
        let mut app = StudioApp::blank(false, false)?;
        let area = Rect::new(0, 0, 960, 540);
        app.ui.last_cell_px = (1, 1);
        app.viewport = SlideViewport::fullscreen(area, (1, 1), 960., 540.);
        app.layout.canvas = area;
        app.hits.push(area, StudioHit::CanvasStage);
        Ok(app)
    }

    fn press(app: &mut StudioApp, code: KeyCode, mods: KeyModifiers) -> Result<()> {
        assert!(route(app, &Event::Key(KeyEvent::new(code, mods)))?);
        Ok(())
    }

    fn click(app: &mut StudioApp, pt: Pt) -> Result<()> {
        for kind in [Press(Primary), Release(Primary)] {
            mouse(
                app,
                MouseEvent {
                    kind,
                    column: pt[0] as u16,
                    row: pt[1] as u16,
                    modifiers: KeyModifiers::NONE,
                },
            )?;
        }
        Ok(())
    }

    #[test]
    fn placeholder_click_is_lazy_and_inherits_the_layout() -> Result<()> {
        let mut app = workspace()?;
        let slide = app.ui.selected_slide_id;
        let guide = app.ensure_scene(slide)?.placeholder_guides[0].clone();
        let [x, y, w, h] = guide.rect_pt;
        let center = [x + w / 2., y + h / 2.];
        click(&mut app, center)?;
        assert!(app.manip.text_draft.is_some() && app.draft.is_empty());
        assert!(app.session.deck().shapes(slide)?.is_empty());
        press(&mut app, Esc, KeyModifiers::NONE)?;
        assert!(!app.dirty && !app.session.can_undo());
        click(&mut app, center)?;
        route(&mut app, &Event::Paste("한글".into()))?;
        assert!(!app.dirty);
        press(&mut app, Enter, KeyModifiers::NONE)?;
        assert_eq!(app.draft, "한글\n");
        press(&mut app, Esc, KeyModifiers::NONE)?;
        let shapes = app.session.deck().shapes(slide)?;
        assert_eq!(shapes.len(), 1);
        assert_eq!(shapes[0].raw_xfrm, None);
        assert_eq!(
            shapes[0].placeholder,
            Some(PlaceholderRef {
                kind: guide.kind,
                idx: guide.idx
            })
        );
        assert_eq!(app.ui.selected_shape_id, Some(shapes[0].id));
        assert_eq!(app.deck_epoch, 1);
        assert_eq!(app.ensure_scene(slide)?.placeholder_guides.len(), 1);
        Ok(())
    }

    #[test]
    fn placement_multi_selection_and_shape_keys() -> Result<()> {
        let mut app = workspace()?;
        let slide = app.ui.selected_slide_id;
        app.perform_action(ActionId::InsertRect);
        let deck = app.session.deck();
        let shapes = deck.shapes(slide)?;
        let a = transform(&shapes[0]).unwrap();
        let b = free_placement(&shapes, &deck.summary().slide_size, a.ext_cx, a.ext_cy);
        assert!((b.off_x - a.off_x).abs() >= a.ext_cx || (b.off_y - a.off_y).abs() >= a.ext_cy);
        let mut node = shapes[0].clone();
        node.id = 0;
        node.raw_xfrm = Some(b);
        app.apply_deck_edits(
            &[PptxEdit::AddShape {
                slide_id: slide,
                shape: Box::new(node),
            }],
            None,
        )?;
        select(&mut app, [shapes[0].id]);
        press(&mut app, Char('a'), KeyModifiers::CONTROL)?;
        assert_eq!(selection(&app).len(), 2);
        click(&mut app, [480., 270.])?;
        assert_eq!(selection(&app), BTreeSet::from([shapes[0].id]));
        press(&mut app, Right, KeyModifiers::NONE)?;
        press(&mut app, Left, KeyModifiers::SHIFT)?;
        assert_eq!(
            app.session.deck().shapes(slide)?[0].raw_xfrm.unwrap().off_x,
            a.off_x + 38100
        );
        press(&mut app, Tab, KeyModifiers::NONE)?;
        assert_ne!(app.ui.selected_shape_id, Some(shapes[0].id));
        press(&mut app, Char('d'), KeyModifiers::CONTROL)?;
        assert_eq!(app.session.deck().shapes(slide)?.len(), 3);
        Ok(())
    }

    #[test]
    fn format_preserves_selection_geometry_and_original() -> Result<()> {
        let mut app = workspace()?;
        let slide = app.ui.selected_slide_id;
        app.perform_action(ActionId::InsertTextBox);
        let id = app.ui.selected_shape_id.unwrap();
        begin_new_textbox(&mut app, slide, id)?;
        assert!(app.draft.is_empty());
        route(&mut app, &Event::Paste("Hello".into()))?;
        press(&mut app, Enter, KeyModifiers::CONTROL)?;
        let x = Transform2D {
            off_x: 1234567,
            off_y: 765432,
            ext_cx: 3000123,
            ext_cy: 1500007,
            rot_60k: 345678,
            ..Default::default()
        };
        apply(
            &mut app,
            &[PptxEdit::MoveResizeRotateShape {
                slide_id: slide,
                shape_id: id,
                xfrm: x,
            }],
            BTreeSet::from([id]),
        )?;
        apply_shape_format(
            &mut app,
            ShapeFormatPatch::Fill(super::super::solid([12, 98, 37])),
        )?;
        apply_text_format(&mut app, TextFormatPatch::Bold(true))?;
        apply_text_format(&mut app, TextFormatPatch::Color([12, 34, 56]))?;
        begin_text(&mut app, id, None)?;
        let before = app.inline_target.as_ref().unwrap().original.clone();
        assert_eq!(app.draft, "Hello");
        apply_text_format(&mut app, TextFormatPatch::Italic(true))?;
        assert_eq!(app.inline_target.as_ref().unwrap().original, before);
        press(&mut app, Esc, KeyModifiers::NONE)?;
        assert_eq!(app.ui.selected_shape_id, Some(id));
        assert_eq!(app.manip.selected_ids, BTreeSet::from([id]));
        let shape = app.session.deck().shapes(slide)?.remove(0);
        assert_eq!(shape.raw_xfrm, Some(x));
        let ShapeKind::Shape {
            text: Some(body), ..
        } = shape.kind
        else {
            panic!()
        };
        let style = &body.paragraphs[0].runs[0].style;
        assert_eq!((style.bold, style.italic), (Some(true), Some(true)));
        assert_eq!(style.fill, Some(super::super::solid([12, 34, 56])));
        app.toggle_drawer(DrawerKind::Format);
        let area = Rect::new(0, 0, 160, 44);
        app.render_pixel_rgba(area, (8, 16)).unwrap();
        assert!(app
            .hits
            .find_rect(|h| matches!(h, StudioHit::FormatField(_)))
            .is_some());
        Ok(())
    }

    #[test]
    fn merged_cell_tab_keeps_other_runs_links_and_fills() -> Result<()> {
        let mut app = workspace()?;
        let slide_id = app.ui.selected_slide_id;
        app.perform_action(ActionId::InsertTable);
        let id = app.ui.selected_shape_id.unwrap();
        let mut t = table(&app, id)?;
        t.rows[0].cells[0].grid_span = 2;
        t.rows[0].cells[1].h_merge = true;
        t.rows[0].cells[2].row_span = 2;
        t.rows[1].cells[2].v_merge = true;
        let other = &mut t.rows[2].cells[0];
        other.text = super::super::text_body("다른 셀", false);
        other.text.paragraphs[0].runs[0].style.bold = Some(true);
        other.borders.insert(
            "lnT".into(),
            bitefoundry_pptx::LineSpec {
                width_emu: Some(25400),
                fill: super::super::solid([90, 40, 30]),
                ..Default::default()
            },
        );
        other.text.paragraphs[0].runs.push(TextRun {
            text: "2".into(),
            field_type: Some("slidenum".into()),
            ..Default::default()
        });
        other.text.paragraphs[0].runs[0].hyperlink = Some(
            bitefoundry_pptx::HyperlinkAction::External("https://example.com/".into()),
        );
        app.apply_deck_edits(
            &[PptxEdit::SetTable {
                slide_id,
                shape_id: Some(id),
                xfrm: None,
                table: t,
            }],
            None,
        )?;
        let t = table(&app, id)?;
        let first = &app.ensure_scene(slide_id)?.table_cells[0];
        let [x, y, w, h] = first.rect_pt;
        let point = map(matrix(first.transform), [x + w * 0.75, y + h / 2.]);
        click(&mut app, point)?;
        assert_eq!(app.ui.table_cell, Some((id, 0, 0)));
        press(&mut app, F(2), KeyModifiers::NONE)?;
        route(&mut app, &Event::Paste("cell".into()))?;
        press(&mut app, Tab, KeyModifiers::NONE)?;
        assert_eq!(app.ui.table_cell, Some((id, 0, 2)));
        press(&mut app, BackTab, KeyModifiers::SHIFT)?;
        assert_eq!(app.draft, "cell");
        press(&mut app, Tab, KeyModifiers::SHIFT)?;
        assert_eq!(app.ui.table_cell, Some((id, 2, 2)));
        route(&mut app, &Event::Paste("cancel".into()))?;
        press(&mut app, Esc, KeyModifiers::NONE)?;
        app.ui.table_cell = Some((id, 1, 1));
        press(&mut app, Enter, KeyModifiers::NONE)?;
        press(&mut app, Tab, KeyModifiers::NONE)?;
        assert_eq!(app.ui.table_cell, Some((id, 2, 0)));
        press(&mut app, Tab, KeyModifiers::NONE)?;
        route(&mut app, &Event::Paste("committed".into()))?;
        press(&mut app, Enter, KeyModifiers::NONE)?;
        let after = table(&app, id)?;
        assert_eq!(
            super::super::plain(&after.rows[2].cells[1].text),
            "committed"
        );
        assert_eq!(super::super::plain(&after.rows[0].cells[0].text), "cell");
        assert_eq!(super::super::plain(&after.rows[2].cells[2].text), "");
        let old = &t.rows[2].cells[0];
        let new = &after.rows[2].cells[0];
        assert_eq!(old.fill, new.fill);
        assert!(!old.borders.is_empty());
        assert_eq!(old.borders, new.borders);
        assert_eq!(
            new.text.paragraphs[0].runs[1].field_type.as_deref(),
            Some("slidenum")
        );
        let run = |cell: &bitefoundry_pptx::TableCell| {
            let mut r = cell.text.paragraphs[0].runs[0].clone();
            r.xml_span = None;
            r
        };
        assert_eq!(run(old), run(new));
        Ok(())
    }

    #[test]
    fn interleaved_documents_never_commit_the_other_draft() -> Result<()> {
        let mut first = workspace()?;
        let mut second = workspace()?;
        for app in [&mut first, &mut second] {
            app.perform_action(ActionId::InsertRect);
            let id = app.ui.selected_shape_id.unwrap();
            begin_text(app, id, None)?;
        }
        route(&mut second, &Event::Paste("second".into()))?;
        let revision = first.deck_epoch;
        assert!(finish_text(&mut first, true).is_err());
        assert_eq!(first.deck_epoch, revision);
        finish_text(&mut second, true)?;
        Ok(())
    }

    #[test]
    fn outside_click_commits_then_dispatches_once_and_right_click_selects() -> Result<()> {
        let mut app = workspace()?;
        let slide = app.ui.selected_slide_id;
        app.perform_action(ActionId::InsertRect);
        let id = app.ui.selected_shape_id.unwrap();
        select(&mut app, []);
        mouse(
            &mut app,
            MouseEvent {
                kind: Press(MouseButton::Right),
                column: 480,
                row: 270,
                modifiers: KeyModifiers::NONE,
            },
        )?;
        assert_eq!(app.ui.selected_shape_id, Some(id));
        assert_eq!(
            app.ui.active_popover,
            Some(super::super::RibbonPopover::ContextMenu {
                x: 480,
                y: 270,
                slide_index: None
            })
        );
        app.ui.active_popover = None;
        begin_text(&mut app, id, None)?;
        route(&mut app, &Event::Paste("first click".into()))?;
        let area = app.layout.canvas;
        app.hits.push(
            Rect::new(0, 0, 10, 2),
            StudioHit::Action(ActionId::NewSlide),
        );
        super::super::input::handle_event(
            &mut app,
            Event::Mouse(MouseEvent {
                kind: Press(Primary),
                column: 1,
                row: 1,
                modifiers: KeyModifiers::NONE,
            }),
            area,
        );
        assert_eq!(app.session.deck().slides().len(), 2);
        assert_ne!(app.ui.selected_slide_id, slide);
        let shapes = app.session.deck().shapes(slide)?;
        let ShapeKind::Shape {
            text: Some(body), ..
        } = &shapes[0].kind
        else {
            panic!()
        };
        assert_eq!(super::super::plain(body), "first click");
        Ok(())
    }

    #[test]
    fn soft_break_offsets_are_utf8_safe_during_paint() -> Result<()> {
        let mut app = workspace()?;
        app.perform_action(ActionId::InsertRect);
        let shape_id = app.ui.selected_shape_id.unwrap();
        let slide_id = app.ui.selected_slide_id;
        let mut text = super::super::text_body("한", false);
        text.paragraphs[0].runs.extend([
            TextRun {
                line_break: true,
                ..Default::default()
            },
            TextRun {
                text: "글🦀".into(),
                ..Default::default()
            },
        ]);
        app.apply_deck_edits(
            &[PptxEdit::SetText {
                slide_id,
                shape_id,
                text,
            }],
            None,
        )?;
        begin_text(&mut app, shape_id, None)?;
        assert_eq!(app.draft, "한\n글🦀");
        press(&mut app, Up, KeyModifiers::NONE)?;
        assert!(app.editor.caret <= 3);
        press(&mut app, Down, KeyModifiers::NONE)?;
        assert!(app.editor.caret >= 4);
        for at in 0..=app.draft.len() {
            app.editor.caret = at;
            app.render_pixel_rgba(Rect::new(0, 0, 120, 36), (8, 16))
                .unwrap();
        }
        press(&mut app, Esc, KeyModifiers::NONE)?;
        Ok(())
    }
}
