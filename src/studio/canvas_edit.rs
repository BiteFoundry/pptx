//! Slide-space interaction. Mouse motion only changes previews, never the package.
use super::{
    chrome, clipboard,
    geom::{DirtySlots, DrawTool, RulerUnit},
    input::InputOutcome,
    popovers, selection_pane, ActionId, DragKind, DrawerKind, EditMode, FormatPainterMode,
    InPlaceTextDraft, ResizeHandle, RibbonTabId, SlideViewport, SnapGuide, StudioApp,
    StudioFrameView, StudioHit, ViewMode,
};
use crate::render::{
    MediaCache, PlaceholderGuide, SceneAffine, SceneOp, ShapeHitBounds, SlideScene,
};
use anyhow::{ensure, Context, Result};
use bitefoundry_pixel_ui::{PixelSurface, UiFontRole};
use bitefoundry_pptx::{
    shapes::Affine2D, BulletSpec, ColorSpec, ColorTransform, CustomPath, FillSpec,
    GraphicFrameKind, Inheritance, LineJoin, LineSpec, PlaceholderRef, PptxEdit, ShapeGeom,
    ShapeKind, ShapeLock, ShapeNode, SlideSize, TableData, TextBody, TextParagraph, TextRun,
    TextStyle, Transform2D,
};
use bitefoundry_tui_mouse::{ClickKind, HitMap};
use cosmic_text::{FontSystem, SwashCache};
use ratatui::{
    crossterm::event::{
        Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    },
    layout::{Margin, Position, Rect},
};
use std::{borrow::Cow, collections::BTreeSet, rc::Rc};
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

/// Pull the moving marks (slide points, per axis) onto the slide or another shape within 4pt.
fn snap(
    app: &mut StudioApp,
    shapes: &[ShapeNode],
    ids: &BTreeSet<u32>,
    marks: [Vec<f32>; 2],
    delta: &mut Pt,
) {
    let slide = slide_bounds(app);
    // Guides on the x axis are the vertical ones.
    let guides = if app.ui.show_guides {
        [app.ui.guides_v_pt.clone(), app.ui.guides_h_pt.clone()]
    } else {
        Default::default()
    };
    let targets: Vec<Bounds> = std::iter::once(slide)
        .chain(
            shapes
                .iter()
                .filter(|s| !ids.contains(&s.id))
                .filter_map(|s| Some(Frame::new(&transform(s)?).bounds())),
        )
        .collect();
    for (axis, d) in delta.iter_mut().enumerate() {
        let mut best = None;
        let guide_marks = guides[axis].iter().copied();
        for pos in targets
            .iter()
            .flat_map(|t| t.marks(axis))
            .chain(guide_marks)
        {
            for mark in &marks[axis] {
                let diff = pos - (mark + *d);
                if diff.abs() <= 4. && best.is_none_or(|(v, _): (f32, f32)| diff.abs() < v.abs()) {
                    best = Some((diff, pos));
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

/// Every shape with the children of each group after it.
pub(super) fn flat(shapes: &[ShapeNode]) -> Vec<&ShapeNode> {
    let mut out = vec![];
    for s in shapes {
        out.push(s);
        if let ShapeKind::Group { children, .. } = &s.kind {
            out.extend(flat(children));
        }
    }
    out
}

/// The shapes of `slide_id`, from the frame's parsed active slide when it is that slide.
pub(super) fn view_shapes<'a>(view: &StudioFrameView<'a>, slide_id: u32) -> Cow<'a, [ShapeNode]> {
    let active = view.deck.slides().get(view.active_slide_index);
    match view.active_shapes {
        Some(shapes) if active.is_some_and(|s| s.slide_id == slide_id) => Cow::Borrowed(shapes),
        _ => Cow::Owned(view.deck.shapes(slide_id).unwrap_or_default()),
    }
}

/// Shape `id` at any depth of `shapes`.
pub(super) fn find_shape(shapes: &[ShapeNode], id: u32) -> Option<&ShapeNode> {
    flat(shapes).into_iter().find(|s| s.id == id)
}

/// The selected slide's shape `id`.
pub(super) fn view_shape(view: &StudioFrameView<'_>, id: u32) -> Option<ShapeNode> {
    find_shape(&view_shapes(view, view.ui.selected_slide_id), id).cloned()
}

fn union(shapes: &[ShapeNode], ids: &BTreeSet<u32>) -> Option<Bounds> {
    flat(shapes)
        .into_iter()
        .filter(|s| ids.contains(&s.id))
        .filter_map(|s| Some(Frame::new(&transform(s)?).bounds()))
        .reduce(Bounds::union)
}

fn frame_of(b: Bounds) -> Transform2D {
    let emu = |v: f32| (v * EMU).round() as i64;
    Transform2D {
        off_x: emu(b.lo[0]),
        off_y: emu(b.lo[1]),
        ext_cx: emu(b.hi[0] - b.lo[0]),
        ext_cy: emu(b.hi[1] - b.lo[1]),
        ..Default::default()
    }
}

/// Place `x` where it sits in `from` after `from` became `to`.
fn scale_into(mut x: Transform2D, from: &Transform2D, to: &Transform2D) -> Transform2D {
    let k = |a: i64, b: i64| a as f64 / b.max(1) as f64;
    let (sx, sy) = (k(to.ext_cx, from.ext_cx), k(to.ext_cy, from.ext_cy));
    x.off_x = to.off_x + ((x.off_x - from.off_x) as f64 * sx).round() as i64;
    x.off_y = to.off_y + ((x.off_y - from.off_y) as f64 * sy).round() as i64;
    x.ext_cx = (x.ext_cx as f64 * sx).round() as i64;
    x.ext_cy = (x.ext_cy as f64 * sy).round() as i64;
    x
}

fn drag(
    app: &mut StudioApp,
    kind: DragKind,
    p: Pt,
    mods: KeyModifiers,
    release: bool,
) -> Result<()> {
    let shift = mods.contains(KeyModifiers::SHIFT);
    let snapping = app.ui.snap_enabled && !mods.contains(KeyModifiers::ALT);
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
    match kind {
        DragKind::TableCellSelect(id, r0, c0) => {
            if let Some((_, r, c)) = hit_cell(app.ensure_scene(slide_id)?, id, p) {
                app.ui.table_selection = Some((id, (r0, c0), (r, c)));
            }
            return Ok(());
        }
        DragKind::DrawShape(preset) if release => return draw_shape(app, preset, a, p, shift),
        DragKind::DrawShape(_) | DragKind::Pan => return Ok(()),
        _ => {}
    }
    if p == a {
        if release && !shift && kind == DragKind::Move && ids.len() > 1 {
            select(app, app.ui.selected_shape_id);
        }
        // Drop a live preview that ended where it began. Outline drags never replace the scene.
        if release && reshapes(kind) {
            app.clear_scene();
        }
        return Ok(());
    }
    app.clicks.reset();
    if kind == DragKind::Marquee && !release {
        return Ok(());
    }
    let parsed = snapshot(app, slide_id)?;
    let shapes = &parsed.shapes;
    if kind == DragKind::Marquee {
        let r = Bounds::new(a, p);
        let scene = app.ensure_scene(slide_id)?;
        for s in shapes.iter().filter(|s| !s.locks.no_select) {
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
    if reshapes(kind) {
        let id = match kind {
            DragKind::TableRowBorder(id, _) | DragKind::TableColBorder(id, _) => Some(id),
            _ => app.ui.selected_shape_id,
        };
        let mut node = id
            .and_then(|id| super::selected_shape(shapes.clone(), id))
            .context("Select a shape")?;
        let reach = 8. / app.viewport.scale_px_per_pt.max(1e-3);
        let changed = match kind {
            DragKind::AdjustHandle(i) => adjust(&mut node, i, p),
            DragKind::Vertex(path, i) => move_vertex(&mut node, path, i, p),
            DragKind::ConnectorEnd { start } => connect(
                &mut node,
                shapes,
                start,
                p,
                shift,
                snapping.then_some(reach),
            ),
            _ => resize_table(&mut node, kind, a, p),
        };
        return match changed {
            Some(()) => reshape(app, node, release),
            None => Ok(()),
        };
    }
    let nodes = flat(shapes);
    let multi = ids.len() > 1;
    let mut delta = [p[0] - a[0], p[1] - a[1]];
    match kind {
        DragKind::Move => {
            if shift {
                // Keep the dominant direction only.
                delta[usize::from(delta[0].abs() > delta[1].abs())] = 0.;
            }
            if let Some(group) = union(shapes, &ids).filter(|_| snapping) {
                let marks = [0, 1].map(|axis| match shift && delta[axis] == 0. {
                    true => vec![],
                    false => group.marks(axis).to_vec(),
                });
                snap(app, shapes, &ids, marks, &mut delta);
            }
        }
        DragKind::Resize(h) if !multi && snapping && !shift => {
            let one = nodes
                .iter()
                .find(|s| ids.contains(&s.id))
                .and_then(|s| transform(s));
            if let Some(x) = one.filter(|x| x.rot_60k == 0) {
                let at = Frame::new(&x).handle(h);
                let [u, v] = axes(h);
                let marks = [(u, at[0]), (v, at[1])].map(|(on, m)| match on == 0. {
                    true => vec![],
                    false => vec![m],
                });
                snap(app, shapes, &ids, marks, &mut delta);
            }
        }
        _ => {}
    }
    let scaled = match (kind, union(shapes, &ids)) {
        (DragKind::Resize(h), Some(b)) if multi => {
            let from = frame_of(b);
            Some((from, resize(from, h, delta, shift)))
        }
        _ => None,
    };
    for s in nodes.iter().filter(|s| ids.contains(&s.id)) {
        let Some(mut x) = transform(s) else { continue };
        match kind {
            DragKind::Move if !s.locks.no_move => x = translate(x, delta),
            DragKind::Resize(h) if !s.locks.no_resize => {
                x = match &scaled {
                    Some((from, to)) => scale_into(x, from, to),
                    None => resize(x, h, delta, shift),
                }
            }
            DragKind::Rotate if !s.locks.no_rot => {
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
            _ => continue,
        }
        app.manip.previews.insert(s.id, x);
    }
    if release {
        let previews = std::mem::take(&mut app.manip.previews);
        app.manip.snap_guides.clear();
        app.manip.live_angle_deg = None;
        if kind == DragKind::Move && mods.contains(KeyModifiers::CONTROL) {
            // Ctrl+drag drops copies and leaves the originals.
            let emu = |v: f32| (v * EMU).round() as i64;
            return clipboard::duplicate_by(app, &ids, (emu(delta[0]), emu(delta[1])));
        }
        let edits = previews
            .into_iter()
            .map(|(shape_id, xfrm)| PptxEdit::MoveResizeRotateShape {
                slide_id,
                shape_id,
                xfrm,
            })
            .collect::<Vec<_>>();
        apply(app, &edits, ids)?;
    }
    Ok(())
}

/// Show `node` in place of its shape while dragging, and commit it on release.
fn reshape(app: &mut StudioApp, node: ShapeNode, release: bool) -> Result<()> {
    if !release {
        return preview_node(app, &node);
    }
    let slide_id = app.ui.selected_slide_id;
    let id = node.id;
    let edit = match &node.kind {
        ShapeKind::GraphicFrame(GraphicFrameKind::Table(table)) => PptxEdit::SetTable {
            slide_id,
            shape_id: Some(id),
            xfrm: node.raw_xfrm,
            table: table.clone(),
        },
        ShapeKind::Connector { .. } => PptxEdit::UpdateConnector {
            slide_id,
            shape: Box::new(node),
        },
        _ => PptxEdit::UpdateShape {
            slide_id,
            shape: Box::new(node),
        },
    };
    apply(app, &[edit], BTreeSet::from([id]))
}

fn update_preview_scene(
    app: &mut StudioApp,
    slide: u32,
    inherit: &Inheritance,
    shapes: &[ShapeNode],
    edited: Option<&ShapeNode>,
) -> Result<()> {
    app.ensure_system_fonts();
    app.ensure_embedded_fonts();
    let deck = app.session.deck();
    if let (Some(shape), Some((epoch, id, scene))) = (edited, app.scene.as_mut()) {
        if *epoch == app.deck_epoch
            && *id == slide
            && scene.rebuild_shape(deck, &mut app.fonts.fonts, inherit, shape)?
        {
            app.bump_scene_gen();
            return Ok(());
        }
    }
    let scene =
        SlideScene::from_parts_no_fonts(deck, slide, &mut app.fonts.fonts, inherit, shapes)?;
    app.set_scene(slide, scene);
    Ok(())
}

fn preview_node(app: &mut StudioApp, node: &ShapeNode) -> Result<()> {
    fn put(nodes: &mut [ShapeNode], node: &ShapeNode) {
        for n in nodes {
            if n.id == node.id {
                n.clone_from(node);
            } else if let ShapeKind::Group { children, .. } = &mut n.kind {
                put(children, node);
            }
        }
    }
    let slide = app.ui.selected_slide_id;
    let snap = snapshot(app, slide)?;
    let mut shapes = snap.shapes.clone();
    put(&mut shapes, node);
    update_preview_scene(app, slide, &snap.inherit, &shapes, Some(node))
}

/// Drags that show the edited shape itself, through [preview_node].
fn reshapes(kind: DragKind) -> bool {
    matches!(
        kind,
        DragKind::AdjustHandle(_)
            | DragKind::Vertex(..)
            | DragKind::ConnectorEnd { .. }
            | DragKind::TableRowBorder(..)
            | DragKind::TableColBorder(..)
    )
}

/// One slide's shapes and inheritance, parsed once per document revision for
/// drags and live text previews.
struct SlideSnapshot {
    /// (session_id, deck_epoch, package revision, slide_id)
    key: (u64, u64, u64, u32),
    shapes: Vec<ShapeNode>,
    inherit: Inheritance,
}

fn snapshot(app: &StudioApp, slide: u32) -> Result<Rc<SlideSnapshot>> {
    let (s, e, r) = doc_key(app);
    let key = (s, e, r, slide);
    SNAPSHOT.with_borrow_mut(|cache| {
        if let Some(snap) = cache.as_ref().filter(|c| c.key == key) {
            return Ok(snap.clone());
        }
        let (shapes, inherit) = app.session.deck().shapes_with_inheritance(slide)?;
        let snap = Rc::new(SlideSnapshot {
            key,
            shapes,
            inherit,
        });
        *cache = Some(snap.clone());
        Ok(snap)
    })
}

/// The open document revision: (session_id, deck_epoch, package revision).
fn doc_key(app: &StudioApp) -> (u64, u64, u64) {
    let revision = app.session.deck().package().revision();
    (app.session_id, app.deck_epoch, revision)
}

/// Arm the canvas so the next press and drag draws a `preset` shape.
pub fn begin_draw_shape(app: &mut StudioApp, preset: &'static str) {
    app.ui.table_cell = None;
    app.ui.selected_shape_id = None;
    app.manip = super::DirectManipState {
        drag: Some(DragKind::DrawShape(preset)),
        anchor_pt: [f32::NAN; 2],
        current_pt: [f32::NAN; 2],
        ..Default::default()
    };
}

fn draw_shape(app: &mut StudioApp, preset: &str, a: Pt, p: Pt, shift: bool) -> Result<()> {
    let slide_id = app.current_slide_id().context("No slide selected")?;
    let mut d = [p[0] - a[0], p[1] - a[1]];
    if shift {
        let side = d[0].abs().max(d[1].abs());
        d = d.map(|v| side.copysign(v));
    }
    // A click without a drag drops the default size.
    let (lo, size) = if d[0].abs() < 2. && d[1].abs() < 2. {
        (a, [144., 90.])
    } else {
        (
            [a[0].min(a[0] + d[0]), a[1].min(a[1] + d[1])],
            d.map(f32::abs),
        )
    };
    let emu = |v: f32| (v * EMU).round() as i64;
    let xfrm = Transform2D {
        off_x: emu(lo[0]),
        off_y: emu(lo[1]),
        ext_cx: emu(size[0]),
        ext_cy: emu(size[1]),
        ..Default::default()
    };
    let mut edit = super::add_shape(slide_id, xfrm, ActionId::InsertRect, rounded_text());
    if let PptxEdit::AddShape { shape, .. } = &mut edit {
        if let ShapeKind::Shape { geom, .. } = &mut shape.kind {
            *geom = Some(ShapeGeom::Preset {
                name: preset.into(),
                av_lst: vec![],
            });
        }
    }
    app.apply_deck_edits(&[edit], None)?;
    let last = app.session.deck().shapes(slide_id)?.last().map(|s| s.id);
    select(app, last);
    Ok(())
}

fn guide(av: &[(String, String)], name: &str, default: f32) -> f32 {
    av.iter()
        .find(|(n, _)| n == name)
        .and_then(|(_, f)| f.strip_prefix("val ")?.trim().parse().ok())
        .unwrap_or(default)
}

/// The vertical factor of the star5 preset.
const STAR: f32 = 1.10557;

/// The yellow handles of a preset in its local points.
fn adjust_points(name: &str, av: &[(String, String)], w: f32, h: f32) -> Vec<Pt> {
    let ss = w.min(h);
    let g = |n: &str, d: f32| guide(av, n, d) / 1e5;
    match name {
        "roundRect" => vec![[ss * g("adj", 16667.), 0.]],
        "trapezoid" | "parallelogram" => vec![[ss * g("adj", 25000.), 0.]],
        "chevron" => vec![[w - ss * g("adj", 50000.), 0.]],
        "donut" => vec![[ss * g("adj", 25000.), h / 2.]],
        "star5" => vec![[w / 2., h / 2. * STAR * (1. - 2. * g("adj", 19098.))]],
        "rightArrow" => vec![
            [0., h / 2. * (1. - g("adj1", 50000.))],
            [w - ss * g("adj2", 50000.), 0.],
        ],
        "leftArrow" => vec![
            [w, h / 2. * (1. - g("adj1", 50000.))],
            [ss * g("adj2", 50000.), 0.],
        ],
        "upArrow" => vec![
            [w / 2. * (1. - g("adj1", 50000.)), h],
            [0., ss * g("adj2", 50000.)],
        ],
        "downArrow" => vec![
            [w / 2. * (1. - g("adj1", 50000.)), 0.],
            [0., h - ss * g("adj2", 50000.)],
        ],
        "wedgeRoundRectCallout" => vec![[
            w / 2. + w * g("adj1", -20833.),
            h / 2. + h * g("adj2", 62500.),
        ]],
        _ => vec![],
    }
}

/// The guide values that put handle `i` of a preset at local point `[x, y]`.
fn adjust_values(name: &str, i: usize, [x, y]: Pt, w: f32, h: f32) -> Vec<(&'static str, f32)> {
    let (w, h) = (w.max(1e-3), h.max(1e-3));
    let ss = w.min(h);
    let k = |v: f32| v / ss * 1e5;
    match (name, i) {
        ("roundRect" | "donut", _) => vec![("adj", k(x).clamp(0., 50000.))],
        ("trapezoid", _) => vec![("adj", k(x).clamp(0., 50000. * w / ss))],
        ("parallelogram", _) => vec![("adj", k(x).clamp(0., 1e5 * w / ss))],
        ("chevron", _) => vec![("adj", k(w - x).clamp(0., 1e5 * w / ss))],
        ("star5", _) => vec![(
            "adj",
            ((1. - y / (h / 2. * STAR)) * 50000.).clamp(0., 50000.),
        )],
        ("rightArrow" | "leftArrow", 0) => vec![("adj1", ((1. - 2. * y / h) * 1e5).clamp(0., 1e5))],
        ("rightArrow", _) => vec![("adj2", k(w - x).clamp(0., 1e5 * w / ss))],
        ("leftArrow", _) => vec![("adj2", k(x).clamp(0., 1e5 * w / ss))],
        ("upArrow" | "downArrow", 0) => vec![("adj1", ((1. - 2. * x / w) * 1e5).clamp(0., 1e5))],
        ("upArrow", _) => vec![("adj2", k(y).clamp(0., 1e5 * h / ss))],
        ("downArrow", _) => vec![("adj2", k(h - y).clamp(0., 1e5 * h / ss))],
        ("wedgeRoundRectCallout", _) => {
            vec![("adj1", (x / w - 0.5) * 1e5), ("adj2", (y / h - 0.5) * 1e5)]
        }
        _ => vec![],
    }
}

fn adjust(node: &mut ShapeNode, i: usize, p: Pt) -> Option<()> {
    let frame = Frame::new(&transform(node)?);
    let local = map(frame.tx.invert()?, p);
    let ShapeKind::Shape {
        geom: Some(ShapeGeom::Preset { name, av_lst }),
        ..
    } = &mut node.kind
    else {
        return None;
    };
    for (g, v) in adjust_values(name, i, local, frame.w, frame.h) {
        let fmla = format!("val {}", v.round() as i64);
        match av_lst.iter_mut().find(|(n, _)| n == g) {
            Some(entry) => entry.1 = fmla,
            None => av_lst.push((g.into(), fmla)),
        }
    }
    Some(())
}

/// Numeric `a:pt` tags of a custom path, with their byte ranges.
fn path_points(xml: &str) -> Vec<(std::ops::Range<usize>, Pt)> {
    let mut out = vec![];
    let mut from = 0;
    while let Some(i) = xml[from..].find("<a:pt ") {
        let start = from + i;
        let Some(len) = xml[start..].find("/>") else {
            break;
        };
        let end = start + len + 2;
        let tag = &xml[start..end];
        let num = |name: &str| {
            let key = format!(" {name}=\"");
            let at = tag.find(&key)? + key.len();
            tag[at..].split('"').next()?.parse::<f32>().ok()
        };
        if let (Some(x), Some(y)) = (num("x"), num("y")) {
            out.push((start..end, [x, y]));
        }
        from = end;
    }
    out
}

fn path_scale(x: &Transform2D, path: &CustomPath) -> Pt {
    [
        x.ext_cx as f32 / EMU / path.w.unwrap_or(x.ext_cx).max(1) as f32,
        x.ext_cy as f32 / EMU / path.h.unwrap_or(x.ext_cy).max(1) as f32,
    ]
}

/// Freeform vertices as path index, point index and local points.
fn vertices(node: &ShapeNode) -> Vec<(usize, usize, Pt)> {
    let (
        Some(x),
        ShapeKind::Shape {
            geom: Some(ShapeGeom::Custom { paths, .. }),
            ..
        },
    ) = (transform(node), &node.kind)
    else {
        return vec![];
    };
    let mut out = vec![];
    for (i, path) in paths.iter().enumerate() {
        let [sx, sy] = path_scale(&x, path);
        for (j, (_, [px, py])) in path_points(&path.xml_cmds).into_iter().enumerate() {
            out.push((i, j, [px * sx, py * sy]));
        }
    }
    out
}

fn move_vertex(node: &mut ShapeNode, path: usize, i: usize, p: Pt) -> Option<()> {
    let x = transform(node)?;
    let [lx, ly] = map(Frame::new(&x).tx.invert()?, p);
    let ShapeKind::Shape {
        geom: Some(ShapeGeom::Custom { paths, .. }),
        ..
    } = &mut node.kind
    else {
        return None;
    };
    let path = paths.get_mut(path)?;
    let [sx, sy] = path_scale(&x, path);
    let (range, _) = path_points(&path.xml_cmds).into_iter().nth(i)?;
    let (w, h) = (path.w.unwrap_or(x.ext_cx), path.h.unwrap_or(x.ext_cy));
    let to = [
        ((lx / sx).round() as i64).clamp(0, w),
        ((ly / sy).round() as i64).clamp(0, h),
    ];
    path.xml_cmds
        .replace_range(range, &format!(r#"<a:pt x="{}" y="{}"/>"#, to[0], to[1]));
    Some(())
}

/// Both ends of a connector, start first.
fn ends(x: &Transform2D) -> [Pt; 2] {
    let f = Frame::new(x);
    [map(f.tx, [0., 0.]), map(f.tx, [f.w, f.h])]
}

/// Move one end of a connector to `p`, onto a connection site within `snap` points.
fn connect(
    node: &mut ShapeNode,
    shapes: &[ShapeNode],
    start: bool,
    p: Pt,
    shift: bool,
    snap: Option<f32>,
) -> Option<()> {
    let mut x = transform(node)?;
    let [s, e] = ends(&x);
    let fixed = if start { e } else { s };
    let mut end = p;
    if shift {
        let (dx, dy) = (p[0] - fixed[0], p[1] - fixed[1]);
        let step = std::f32::consts::FRAC_PI_4;
        let angle = (dy.atan2(dx) / step).round() * step;
        let len = dx.hypot(dy);
        end = [fixed[0] + len * angle.cos(), fixed[1] + len * angle.sin()];
    }
    let mut link = None;
    if let Some(mut best) = snap {
        for s in shapes
            .iter()
            .filter(|s| s.id != node.id && !matches!(s.kind, ShapeKind::Connector { .. }))
        {
            let Some(sx) = transform(s) else { continue };
            for site in 0..4 {
                let (u, v) = bitefoundry_pptx::shapes::connection_site_point(&sx, site);
                let q = [u as f32 / EMU, v as f32 / EMU];
                let d = (q[0] - p[0]).hypot(q[1] - p[1]);
                if d <= best {
                    (best, end, link) = (d, q, Some((s.id, site)));
                }
            }
        }
    }
    let [a, b] = if start { [end, fixed] } else { [fixed, end] };
    let emu = |v: f32| (v * EMU).round() as i64;
    x.off_x = emu(a[0].min(b[0]));
    x.off_y = emu(a[1].min(b[1]));
    x.ext_cx = emu((a[0] - b[0]).abs());
    x.ext_cy = emu((a[1] - b[1]).abs());
    x.flip_h = b[0] < a[0];
    x.flip_v = b[1] < a[1];
    x.rot_60k = 0;
    node.raw_xfrm = Some(x);
    let ShapeKind::Connector {
        start_cxn, end_cxn, ..
    } = &mut node.kind
    else {
        return None;
    };
    *if start { start_cxn } else { end_cxn } = link;
    Some(())
}

/// Column and row edges of a rendered table in its cells' space, and that space.
fn table_lines(scene: &SlideScene, id: u32) -> Option<(Transform, [Vec<f32>; 2])> {
    let cells: Vec<_> = scene
        .table_cells
        .iter()
        .filter(|c| c.shape_id == id)
        .collect();
    let tx = matrix(cells.first()?.transform);
    let edges = |axis: usize| {
        let index = |c: &&&crate::render::TableCellHit| if axis == 0 { c.col } else { c.row };
        let n = cells.iter().map(|c| index(&c)).max()? + 1;
        let mut out: Vec<f32> = (0..n)
            .map(|i| {
                cells
                    .iter()
                    .filter(|c| index(c) == i)
                    .map(|c| c.rect_pt[axis])
                    .fold(f32::NAN, f32::min)
            })
            .collect();
        out.push(
            cells
                .iter()
                .map(|c| c.rect_pt[axis] + c.rect_pt[axis + 2])
                .fold(f32::NAN, f32::max),
        );
        Some(out)
    };
    Some((tx, [edges(0)?, edges(1)?]))
}

/// The border of table `id` within `tol` points of `pt`, and the size before it.
fn border_at(scene: &SlideScene, id: u32, pt: Pt, tol: Pt) -> Option<(DragKind, f32)> {
    let (tx, [xs, ys]) = table_lines(scene, id)?;
    let [x, y] = map(tx.invert()?, pt);
    let inside =
        |v: f32, lines: &[f32], t: f32| v >= lines[0] - t && v <= lines[lines.len() - 1] + t;
    if !inside(x, &xs, tol[0]) || !inside(y, &ys, tol[1]) {
        return None;
    }
    let near = |v: f32, lines: &[f32], t: f32| {
        (1..lines.len())
            .filter(|&k| (lines[k] - v).abs() <= t && (lines[k] - lines[k - 1]).is_finite())
            .min_by(|&i, &j| (lines[i] - v).abs().total_cmp(&(lines[j] - v).abs()))
    };
    if let Some(k) = near(y, &ys, tol[1]) {
        return Some((DragKind::TableRowBorder(id, k), ys[k] - ys[k - 1]));
    }
    near(x, &xs, tol[0]).map(|k| (DragKind::TableColBorder(id, k), xs[k] - xs[k - 1]))
}

fn resize_table(node: &mut ShapeNode, kind: DragKind, a: Pt, p: Pt) -> Option<()> {
    const MIN: i64 = 127_000;
    let mut x = transform(node)?;
    let inv = Frame::new(&x).tx.invert()?;
    let (la, lp) = (map(inv, a), map(inv, p));
    let ShapeKind::GraphicFrame(GraphicFrameKind::Table(t)) = &mut node.kind else {
        return None;
    };
    match kind {
        DragKind::TableRowBorder(_, k) => {
            let row = t.rows.get_mut(k.checked_sub(1)?)?;
            row.height_emu = (((BORDER.get() + lp[1] - la[1]) * EMU).round() as i64).max(MIN);
            x.ext_cy = t.rows.iter().map(|r| r.height_emu).sum();
        }
        DragKind::TableColBorder(_, k) => {
            let d = ((lp[0] - la[0]) * EMU).round() as i64;
            let i = k.checked_sub(1)?;
            let left = *t.cols_emu.get(i)?;
            match t.cols_emu.get(k).copied() {
                // An inner border trades width between its two columns.
                Some(right) => {
                    let d = d.max(MIN - left).min(right - MIN);
                    t.cols_emu[i] += d;
                    t.cols_emu[k] -= d;
                }
                None => t.cols_emu[i] = (left + d).max(MIN),
            }
            x.ext_cx = t.cols_emu.iter().sum();
        }
        _ => return None,
    }
    node.raw_xfrm = Some(x);
    Some(())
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
    match action {
        Copy | Cut | Paste => return clipboard::perform_action(app, action),
        FlipH | FlipV => return flip_selected(app, action == FlipH),
        Rotate90Cw | Rotate90Ccw => return rotate_selected_90(app, action == Rotate90Cw),
        ToggleLock => return toggle_lock_selected(app),
        ToggleNumbering => return edit_paragraphs(app, toggle_numbering),
        IndentIncrease | IndentDecrease => {
            let delta = if action == IndentIncrease { 1 } else { -1 };
            return edit_paragraphs(app, |ps| shift_level(ps, delta));
        }
        _ => {}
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

/// Apply `f` to every selected frame; rotations skip rotation-locked shapes.
fn transform_selected(
    app: &mut StudioApp,
    rotates: bool,
    f: impl Fn(&mut Transform2D),
) -> Result<()> {
    let slide_id = app.ui.selected_slide_id;
    let ids = selection(app);
    ensure!(!ids.is_empty(), "Select a shape");
    let edits: Vec<_> = flat(&app.session.deck().shapes(slide_id)?)
        .into_iter()
        .filter(|s| ids.contains(&s.id) && !(rotates && s.locks.no_rot))
        .filter_map(|s| {
            let mut xfrm = transform(s)?;
            f(&mut xfrm);
            Some(PptxEdit::MoveResizeRotateShape {
                slide_id,
                shape_id: s.id,
                xfrm,
            })
        })
        .collect();
    ensure!(!edits.is_empty(), "The selected shapes are locked");
    apply(app, &edits, ids)
}

/// Mirror the selection; a rotated shape keeps its look mirrored.
pub fn flip_selected(app: &mut StudioApp, horizontal: bool) -> Result<()> {
    transform_selected(app, false, |x| {
        if horizontal {
            x.flip_h = !x.flip_h;
        } else {
            x.flip_v = !x.flip_v;
        }
        x.rot_60k = (21_600_000 - x.rot_60k).rem_euclid(21_600_000);
    })
}

pub fn rotate_selected_90(app: &mut StudioApp, clockwise: bool) -> Result<()> {
    let step = if clockwise { 5_400_000 } else { -5_400_000 };
    transform_selected(app, true, |x| {
        x.rot_60k = (x.rot_60k + step).rem_euclid(21_600_000)
    })
}

/// Lock position, size and rotation of the selection, or unlock it when all are locked.
pub fn toggle_lock_selected(app: &mut StudioApp) -> Result<()> {
    let slide_id = app.ui.selected_slide_id;
    let ids = selection(app);
    let shapes = app.session.deck().shapes(slide_id)?;
    let chosen: Vec<&ShapeNode> = flat(&shapes)
        .into_iter()
        .filter(|s| ids.contains(&s.id))
        .collect();
    ensure!(!chosen.is_empty(), "Select a shape");
    let lock = !chosen.iter().all(|s| s.locks.no_move);
    let edits: Vec<_> = chosen
        .iter()
        .map(|s| PptxEdit::SetShapeLock {
            slide_id,
            shape_id: s.id,
            lock: ShapeLock {
                no_move: lock,
                no_resize: lock,
                no_rot: lock,
                ..s.locks
            },
        })
        .collect();
    apply(app, &edits, ids)
}

/// Text style of the first run, fill and outline.
type Format = (
    Option<TextStyle>,
    Option<FillSpec>,
    Option<Option<LineSpec>>,
);

fn format_of(node: &ShapeNode) -> Format {
    match &node.kind {
        ShapeKind::Shape {
            fill, line, text, ..
        } => (
            text.as_ref()
                .and_then(|t| {
                    t.paragraphs
                        .iter()
                        .flat_map(|p| &p.runs)
                        .find(|r| !r.line_break)
                })
                .map(|r| r.style.clone()),
            Some(fill.clone()),
            Some(line.as_deref().cloned()),
        ),
        ShapeKind::Connector { line, .. } => (None, None, Some(line.as_deref().cloned())),
        ShapeKind::Group { children, .. } => children.first().map(format_of).unwrap_or_default(),
        _ => (None, None, None),
    }
}

/// Pick up the selected shape's format for the next click, or for every click until Esc.
pub fn capture_format(app: &mut StudioApp, locked: bool) -> Result<()> {
    let id = app
        .ui
        .selected_shape_id
        .context("Select the shape to copy formatting from")?;
    let shapes = app.session.deck().shapes(app.ui.selected_slide_id)?;
    let node = super::selected_shape(shapes, id).context("Select a shape")?;
    PAINTER.set(Some(format_of(&node)));
    app.ui.format_painter = if locked {
        FormatPainterMode::Locked
    } else {
        FormatPainterMode::Single
    };
    Ok(())
}

/// Give shape `id` the captured format as one undo step.
fn paint_format(app: &mut StudioApp, id: u32) -> Result<()> {
    let slide_id = app.ui.selected_slide_id;
    let shapes = app.session.deck().shapes(slide_id)?;
    if PAINTER.with_borrow(Option::is_none) {
        // The painter was armed from the ribbon: the source is still selected.
        let source = app
            .ui
            .selected_shape_id
            .and_then(|s| super::selected_shape(shapes.clone(), s))
            .context("Select the shape to copy formatting from")?;
        PAINTER.set(Some(format_of(&source)));
    }
    let (style, fill, line) = PAINTER.with_borrow(Clone::clone).unwrap_or_default();
    let mut edits = vec![];
    for mut node in leaves(shapes, &BTreeSet::from([id])) {
        let shape_id = node.id;
        match &mut node.kind {
            ShapeKind::Shape {
                fill: f,
                line: l,
                text,
                ..
            } => {
                if let Some(v) = &fill {
                    f.clone_from(v);
                }
                if let Some(v) = &line {
                    *l = v.clone().map(Box::new);
                }
                let body = match (&style, text.as_deref_mut()) {
                    (Some(st), Some(body)) => {
                        for r in body.paragraphs.iter_mut().flat_map(|p| &mut p.runs) {
                            r.style = st.clone();
                        }
                        Some(body.clone())
                    }
                    _ => None,
                };
                edits.push(PptxEdit::UpdateShape {
                    slide_id,
                    shape: Box::new(node),
                });
                if let Some(text) = body {
                    edits.push(PptxEdit::SetText {
                        slide_id,
                        shape_id,
                        text,
                    });
                }
            }
            ShapeKind::Connector { line: l, .. } => {
                if let Some(v) = &line {
                    *l = v.clone().map(Box::new);
                }
                edits.push(PptxEdit::UpdateConnector {
                    slide_id,
                    shape: Box::new(node),
                });
            }
            _ => {}
        }
    }
    ensure!(!edits.is_empty(), "Formatting applies to shapes and lines");
    apply(app, &edits, BTreeSet::from([id]))?;
    if app.ui.format_painter == FormatPainterMode::Single {
        app.ui.format_painter = FormatPainterMode::Off;
        PAINTER.set(None);
    }
    Ok(())
}

/// Paste text at the draft caret in the caret's style.
pub(super) fn paste_into_draft(app: &mut StudioApp, text: &str) -> Result<()> {
    text_input(app, &Event::Paste(text.replace("\r\n", "\n")))?;
    settle_typing(app);
    Ok(())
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
    edit_working(app, old_caret, |w| match w.typing.take() {
        Some((at, style)) if at == start && start == end && !insert.contains('\n') => {
            insert_styled(&mut w.body, start, &insert, style)
        }
        _ => splice_text(&mut w.body, start, end, &insert),
    })
}

// Typed text after an empty-caret format toggle gets a run of its own.
fn insert_styled(body: &mut TextBody, at: usize, text: &str, style: TextStyle) {
    if body.paragraphs.is_empty() {
        body.paragraphs.push(TextParagraph::default());
    }
    let (i, offset) = paragraph_at(body, at);
    let p = &mut body.paragraphs[i];
    let rest = split_runs(p, offset);
    let blank = |r: &TextRun| {
        r.text.is_empty() && !r.line_break && r.field_type.is_none() && r.equation.is_none()
    };
    p.runs.retain(|r| !blank(r));
    p.runs.push(TextRun {
        text: text.into(),
        style,
        ..Default::default()
    });
    p.runs.extend(rest.into_iter().filter(|r| !blank(r)));
}

// The run a caret at `at` continues: the one ending there, else the paragraph's first.
fn style_at(body: &TextBody, at: usize) -> TextStyle {
    let (i, mut offset) = paragraph_at(body, at);
    let Some(p) = body.paragraphs.get(i) else {
        return TextStyle::default();
    };
    for r in p.runs.iter().filter(|r| !r.line_break) {
        let n = r.text.len();
        if offset <= n {
            return r.style.clone();
        }
        offset -= n;
    }
    p.runs
        .last()
        .map(|r| r.style.clone())
        .or_else(|| p.end_para_rpr.as_deref().cloned())
        .unwrap_or_default()
}

type Cell = (u32, usize, usize);

#[derive(Clone)]
struct Working {
    owner: (u64, u64, u64),
    body: TextBody,
    guide: Option<PlaceholderGuide>,
    /// Style for text typed next at this caret, set by an empty-caret format toggle.
    typing: Option<(usize, TextStyle)>,
    /// Local draft history: the body and caret before each change.
    undo: Vec<(TextBody, usize)>,
    redo: Vec<(TextBody, usize)>,
}

const HISTORY: usize = 64;

impl Working {
    fn check_owner(&self, app: &StudioApp) -> Result<()> {
        ensure!(
            self.owner == doc_key(app),
            "The active document changed. Reopen the text editor."
        );
        Ok(())
    }
}

// One active editor on the Studio event loop, like the native clipboard.
// The shared InPlaceTextDraft holds the byte/style map used by both renderers.
thread_local! {
    static WORKING: std::cell::RefCell<Option<Working>> = const { std::cell::RefCell::new(None) };
    static SNAPSHOT: std::cell::RefCell<Option<Rc<SlideSnapshot>>> = const { std::cell::RefCell::new(None) };
}

/// Forget the open text draft and the parsed slide behind previews.
pub(super) fn clear_working() {
    WORKING.set(None);
    SNAPSHOT.set(None);
}

pub(super) fn placeholder(guide: &PlaceholderGuide, body: TextBody) -> ShapeNode {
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
        style: None,
        locks: Default::default(),
        kind: ShapeKind::Shape {
            geom: None,
            fill: bitefoundry_pptx::FillSpec::None,
            line: None,
            effects: Default::default(),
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
    let slide = app.ui.selected_slide_id;
    let snap = snapshot(app, slide)?;
    let deck = app.session.deck();
    let mut shapes = snap.shapes.clone();
    let mut inherit = Cow::Borrowed(&snap.inherit);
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
        inherit.to_mut().placeholders.push(info);
        shapes.push(node);
    } else {
        replace(&mut shapes, id, &working.body, app.ui.table_cell);
    }
    let edited = working
        .guide
        .is_none()
        .then(|| shapes.iter().find(|s| s.id == id))
        .flatten();
    update_preview_scene(app, slide, &inherit, &shapes, edited)
}

fn draft_for(id: u32, w: &Working, selection: Option<(usize, usize)>) -> InPlaceTextDraft {
    let mut d = text_draft(id, &w.body);
    d.selection = selection;
    // The ribbon reads the last boundary at or before the caret, so a pending
    // typing style is what it shows and what its toggles start from.
    if let Some((_, style)) = &w.typing {
        d.run_boundaries.push((0, style.clone()));
    }
    d
}

fn edit_working(
    app: &mut StudioApp,
    caret: usize,
    change: impl FnOnce(&mut Working),
) -> Result<()> {
    let Some(d) = app.manip.text_draft.as_ref() else {
        return Ok(());
    };
    let (id, selection) = (d.shape_id, d.selection);
    WORKING.with_borrow_mut(|state| {
        let Some(w) = state else { return Ok(()) };
        w.check_owner(app)?;
        let before = w.body.clone();
        change(w);
        if w.body != before {
            if w.undo.len() == HISTORY {
                w.undo.remove(0);
            }
            w.undo.push((before, caret));
            w.redo.clear();
        }
        app.manip.text_draft = Some(draft_for(id, w, selection));
        preview(app, id, w)
    })
}

/// Formats the draft selection. An empty caret formats its paragraph and
/// the text typed next instead of the whole box.
pub(super) fn update_working(
    app: &mut StudioApp,
    change: impl FnOnce(&mut TextBody),
) -> Result<()> {
    let Some(d) = app.manip.text_draft.as_ref() else {
        return Ok(());
    };
    let caret = app.editor.caret;
    if d.selection.is_some_and(|(a, b)| a != b) {
        return edit_working(app, caret, |w| change(&mut w.body));
    }
    edit_working(app, caret, |w| {
        if w.body.paragraphs.is_empty() {
            w.body.paragraphs.push(TextParagraph::default());
        }
        let (i, _) = paragraph_at(&w.body, caret);
        let base = style_at(&w.body, caret);
        let current = match &w.typing {
            Some((at, style)) if *at == caret => style.clone(),
            _ => base.clone(),
        };
        let p = &w.body.paragraphs[i];
        let mut probe = TextBody {
            props: w.body.props.clone(),
            paragraphs: vec![TextParagraph {
                level: p.level,
                style: p.style.clone(),
                runs: vec![TextRun {
                    text: " ".into(),
                    style: current,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            xml_span: None,
        };
        change(&mut probe);
        let Some(q) = probe.paragraphs.into_iter().next() else {
            return;
        };
        let p = &mut w.body.paragraphs[i];
        p.style = q.style;
        p.level = q.level;
        let next = q
            .runs
            .into_iter()
            .next()
            .map(|r| r.style)
            .unwrap_or_default();
        w.typing = (next != base).then_some((caret, next));
    })
}

/// The pending style for text typed next at the caret, if a toggle set one.
pub fn typing_style() -> Option<TextStyle> {
    WORKING.with_borrow(|w| w.as_ref().and_then(|w| w.typing.clone()).map(|(_, s)| s))
}

fn history(app: &mut StudioApp, redo: bool) -> Result<()> {
    app.editor.flush();
    let Some(id) = app.manip.text_draft.as_ref().map(|d| d.shape_id) else {
        return Ok(());
    };
    let caret = app.editor.caret;
    WORKING.with_borrow_mut(|state| {
        let Some(w) = state else { return Ok(()) };
        w.check_owner(app)?;
        let (from, to) = if redo {
            (&mut w.redo, &mut w.undo)
        } else {
            (&mut w.undo, &mut w.redo)
        };
        let Some((body, at)) = from.pop() else {
            return Ok(());
        };
        to.push((std::mem::replace(&mut w.body, body), caret));
        w.typing = None;
        let d = draft_for(id, w, None);
        app.draft.clone_from(&d.plain);
        app.editor.caret = app.draft.floor_char_boundary(at.min(app.draft.len()));
        app.manip.text_draft = Some(d);
        preview(app, id, w)
    })
}

// Drop a pending typing style once the caret leaves where it was set.
fn settle_typing(app: &mut StudioApp) {
    let caret = app.editor.caret;
    let Some(d) = app.manip.text_draft.as_ref() else {
        return;
    };
    let (id, selection) = (d.shape_id, d.selection);
    WORKING.with_borrow_mut(|state| {
        if let Some(w) = state.as_mut().filter(|w| {
            w.typing
                .as_ref()
                .is_some_and(|(at, _)| *at != caret || selection.is_some_and(|(a, b)| a != b))
        }) {
            w.typing = None;
            app.manip.text_draft = Some(draft_for(id, w, selection));
        }
    });
}

fn is_word(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn word_left(s: &str, at: usize) -> usize {
    s[..at]
        .trim_end_matches(|c| !is_word(c))
        .trim_end_matches(is_word)
        .len()
}

fn word_right(s: &str, at: usize) -> usize {
    let rest = s[at..]
        .trim_start_matches(is_word)
        .trim_start_matches(|c: char| !is_word(c) && c != '\n');
    s.len() - rest.len()
}

fn word_at(s: &str, at: usize) -> (usize, usize) {
    let start = s[..at].trim_end_matches(is_word).len();
    let end = s.len() - s[at..].trim_start_matches(is_word).len();
    if start == end {
        (at, at + s[at..].chars().next().map_or(0, char::len_utf8))
    } else {
        (start, end)
    }
}

fn paragraph_span(s: &str, at: usize) -> (usize, usize) {
    let start = s[..at].rfind('\n').map_or(0, |n| n + 1);
    (start, s[at..].find('\n').map_or(s.len(), |n| at + n))
}

// Paragraph commands act on the draft's touched paragraphs, or on every
// paragraph of the selected shapes (group members included).
fn edit_paragraphs(app: &mut StudioApp, f: impl Fn(&mut [TextParagraph])) -> Result<()> {
    if let Some(d) = &app.manip.text_draft {
        let caret = app.editor.caret;
        let (a, b) = d.selection.unwrap_or((caret, caret));
        return edit_working(app, caret, |w| {
            let first = paragraph_at(&w.body, a.min(b)).0;
            let last = paragraph_at(&w.body, a.max(b)).0;
            if let Some(ps) = w.body.paragraphs.get_mut(first..=last) {
                f(ps);
            }
        });
    }
    let slide_id = app.ui.selected_slide_id;
    let ids = selection(app);
    ensure!(!ids.is_empty(), "Select a shape");
    let mut edits = vec![];
    for s in leaves(app.session.deck().shapes(slide_id)?, &ids) {
        if let ShapeKind::Shape {
            text: Some(mut body),
            ..
        } = s.kind
        {
            f(&mut body.paragraphs);
            edits.push(PptxEdit::SetText {
                slide_id,
                shape_id: s.id,
                text: *body,
            });
        }
    }
    ensure!(!edits.is_empty(), "Select a shape with text");
    apply(app, &edits, ids)
}

// Selected shapes, with groups replaced by their members.
fn leaves(nodes: Vec<ShapeNode>, ids: &BTreeSet<u32>) -> Vec<ShapeNode> {
    fn walk(nodes: Vec<ShapeNode>, all: bool, ids: &BTreeSet<u32>, out: &mut Vec<ShapeNode>) {
        for s in nodes {
            let hit = all || ids.contains(&s.id);
            match s.kind {
                ShapeKind::Group { children, .. } => walk(children, hit, ids, out),
                _ if hit => out.push(s),
                _ => {}
            }
        }
    }
    let mut out = vec![];
    walk(nodes, false, ids, &mut out);
    out
}

fn shift_level(ps: &mut [TextParagraph], delta: i8) {
    for p in ps {
        p.level = p.level.saturating_add_signed(delta).min(8);
    }
}

fn toggle_numbering(ps: &mut [TextParagraph]) {
    let on = !ps
        .first()
        .is_some_and(|p| matches!(p.style.bullet, Some(BulletSpec::AutoNum { .. })));
    for p in ps {
        p.style.bullet = Some(if on {
            BulletSpec::AutoNum {
                scheme: "arabicPeriod".into(),
                start_at: 1,
            }
        } else {
            BulletSpec::None
        });
    }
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
            ..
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

pub(super) fn owns(s: &ShapeNode, id: u32) -> bool {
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
        owner: doc_key(app),
        body: target.original.clone(),
        guide,
        typing: None,
        undo: vec![],
        redo: vec![],
    };
    app.manip = Default::default();
    if working.guide.is_none() {
        select(app, [id]);
    }
    // Build the draft scene now so the first frame already shows the editor.
    preview(app, id, &working)?;
    app.manip.text_draft = Some(d);
    WORKING.set(Some(working));
    Ok(())
}

/// Bounds in slide points of the empty placeholder currently being edited, if any.
pub(super) fn active_placeholder_rect() -> Option<[f32; 4]> {
    WORKING.with_borrow(|w| w.as_ref()?.guide.as_ref().map(|g| g.rect_pt))
}

fn begin_special(
    app: &mut StudioApp,
    id: u32,
    original: TextBody,
    guide: Option<PlaceholderGuide>,
) -> Result<()> {
    let action = ActionId::InsertTextBox;
    let ko = app.ui.ko;
    let label = match guide.as_ref().map(|g| g.kind.as_str()) {
        Some("title" | "ctrTitle") if ko => "제목 편집",
        Some("title" | "ctrTitle") => "Edit title",
        Some("subTitle") if ko => "부제목 편집",
        Some("subTitle") => "Edit subtitle",
        Some(_) if ko => "텍스트 편집",
        Some(_) => "Edit text",
        None => action.label(ko),
    };
    app.begin_input(
        EditMode::InlineText {
            shape_id: Some(id),
            is_notes: false,
            label: label.into(),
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
            let alt = k.modifiers.contains(KeyModifiers::ALT);
            let shift = k.modifiers.contains(KeyModifiers::SHIFT);
            match k.code {
                Esc => return finish_text(app, false),
                Enter if shift && !ctrl && !alt => paste = Some("\n".into()),
                Enter if ctrl || alt || app.ui.table_cell.is_some() => {
                    return finish_text(app, true)
                }
                Enter => paste = Some("\n".into()),
                Tab | BackTab if app.ui.table_cell.is_some() => {
                    return advance_cell(app, shift || k.code == BackTab)
                }
                Tab | BackTab => {
                    let delta = if shift || k.code == BackTab { -1 } else { 1 };
                    return edit_paragraphs(app, |ps| shift_level(ps, delta));
                }
                Char('z' | 'Z') if ctrl => return history(app, shift),
                Char('y' | 'Y') if ctrl => return history(app, true),
                Backspace | Delete if ctrl && range.is_empty() => {
                    app.editor.flush();
                    let at = app.editor.caret;
                    let span = if k.code == Backspace {
                        word_left(&app.draft, at)..at
                    } else {
                        at..word_right(&app.draft, at)
                    };
                    app.editor.caret = span.start;
                    app.draft.replace_range(span.clone(), "");
                    return refresh_text(app, span.start);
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
                    } else if ctrl {
                        app.editor.flush();
                        let at = app.draft.floor_char_boundary(app.editor.caret);
                        app.editor.caret = match k.code {
                            Left => word_left(&app.draft, at),
                            Right => word_right(&app.draft, at),
                            Home => 0,
                            _ => app.draft.len(),
                        };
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

/// Ribbon and mini-toolbar text commands act on the open draft and its
/// selection instead of committing it first.
pub fn keeps_draft(hit: Option<StudioHit>) -> bool {
    use ActionId::*;
    match hit {
        Some(StudioHit::MiniToolbarAction(_)) => true,
        Some(StudioHit::Action(id)) => matches!(
            id,
            ToggleBold
                | ToggleItalic
                | ToggleUnderline
                | ToggleStrikethrough
                | ToggleSubscript
                | ToggleSuperscript
                | FontSizeUp
                | FontSizeDown
                | ToggleBullets
                | ToggleNumbering
                | CycleAlign
                | IndentIncrease
                | IndentDecrease
                | ClearFormatting
        ),
        _ => false,
    }
}

thread_local! {
    // Pan drag: start pixel, start pan and points per pixel on each axis.
    static PAN: std::cell::Cell<(Pt, Pt, Pt)> = const { std::cell::Cell::new(([0.; 2], [0.; 2], [0.; 2])) };
    // Space was pressed: the next canvas drag pans.
    static HAND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    // The selection came from a click, so the mini toolbar floats over it.
    static MINI: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    // The freeform whose points are being edited.
    static POINTS: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    // Rendered size of the table row or column whose border is dragged.
    static BORDER: std::cell::Cell<f32> = const { std::cell::Cell::new(0.) };
    static PAINTER: std::cell::RefCell<Option<Format>> = const { std::cell::RefCell::new(None) };
}

/// Lay the slide out again after a zoom or pan, keeping the pan inside the overflow.
fn place(app: &mut StudioApp) {
    let size = &app.session.deck().summary().slide_size;
    let (w, h) = (size.cx_emu as f32 / EMU, size.cy_emu as f32 / EMU);
    let mut v = super::SlideViewport::compute(
        app.layout.canvas,
        app.ui.last_cell_px,
        w,
        h,
        app.ui.zoom,
        app.ui.zoom_fit,
    );
    if !app.ui.zoom_fit {
        let s = v.scale_px_per_pt.max(1e-6);
        for axis in 0..2 {
            let room = ((v.slide_rect_px[axis + 2] - v.canvas_px[axis + 2]) / 2.).max(0.) / s;
            app.ui.pan_pt[axis] = app.ui.pan_pt[axis].clamp(-room, room);
            v.slide_rect_px[axis] -= app.ui.pan_pt[axis] * s;
        }
    }
    app.viewport = v;
}

/// Zoom by `factor` keeping the slide point under `px` in place.
fn zoom_at(app: &mut StudioApp, px: Pt, factor: f32) {
    let q = app.viewport.px_to_pt(px);
    let zoom = if app.ui.zoom_fit { 1. } else { app.ui.zoom };
    app.ui.zoom = (zoom * factor).max(0.1);
    app.ui.zoom_fit = false;
    app.ui.pan_pt = [0.; 2];
    place(app);
    let at = app.viewport.pt_to_px(q);
    let s = app.viewport.scale_px_per_pt.max(1e-6);
    app.ui.pan_pt = [(at[0] - px[0]) / s, (at[1] - px[1]) / s];
    place(app);
}

/// Where shape `id` is drawn on the slide, with the transforms of its groups.
pub(super) fn drawn_bounds(app: &mut StudioApp, slide_id: u32, id: u32) -> Option<ShapeHitBounds> {
    app.require_fonts().ok()?;
    let scene = app.ensure_scene(slide_id).ok()?;
    scene.hit_bounds.iter().find(|b| b.shape_id == id).cloned()
}

/// The part of the slide inside the canvas, less a pixel so that touching its edge is outside.
fn canvas_bounds(app: &StudioApp) -> Option<Bounds> {
    let v = app.viewport;
    let [x, y, w, h] = v.canvas_px;
    (v.scale_px_per_pt > 0. && w > 2. && h > 2.).then(|| {
        Bounds::new(
            v.px_to_pt([x + 1., y + 1.]),
            v.px_to_pt([x + w - 1., y + h - 1.]),
        )
    })
}

/// Whether the canvas shows some of the shape drawn at `b`.
pub(super) fn is_visible(app: &StudioApp, b: &ShapeHitBounds) -> bool {
    canvas_bounds(app).is_some_and(|canvas| intersects(b, canvas))
}

/// Center a zoomed view on the shape drawn at `b` unless the canvas shows all of it. Returns
/// false, with the view as it was, when no pan can show the shape.
pub(super) fn reveal(app: &mut StudioApp, b: &ShapeHitBounds) -> bool {
    let before = (app.ui.pan_pt, app.viewport);
    place(app);
    let [x, y, w, h] = b.local_rect_pt;
    let at = |u: f32, v: f32| map(matrix(b.transform), [x + u * w, y + v * h]);
    let whole = canvas_bounds(app).is_some_and(|c| {
        let corners = [at(0., 0.), at(1., 0.), at(1., 1.), at(0., 1.)];
        (corners.iter()).all(|p| (0..2).all(|i| (c.lo[i]..=c.hi[i]).contains(&p[i])))
    });
    if !whole && !app.ui.zoom_fit {
        let (center, v) = (at(0.5, 0.5), app.viewport);
        app.ui.pan_pt = [center[0] - v.slide_w_pt / 2., center[1] - v.slide_h_pt / 2.];
        place(app);
    }
    let visible = is_visible(app, b);
    if !visible {
        (app.ui.pan_pt, app.viewport) = before;
    }
    visible
}

fn pan_by(app: &mut StudioApp, axis: usize, d: f32) {
    app.ui.pan_pt[axis] += d;
    place(app);
}

fn begin_pan(app: &mut StudioApp, px: Pt, factor: Pt) {
    PAN.set((px, app.ui.pan_pt, factor));
    app.manip.drag = Some(DragKind::Pan);
}

/// Zoom, scroll and pan gestures on the canvas.
fn viewport(app: &mut StudioApp, m: MouseEvent, hit: Option<StudioHit>, px: Pt) -> Option<bool> {
    use MouseEventKind::*;
    let canvas = matches!(
        hit,
        Some(
            StudioHit::CanvasShape(_)
                | StudioHit::CanvasStage
                | StudioHit::Placeholder(_)
                | StudioHit::TableCell(..)
        )
    );
    let ctrl = m.modifiers.contains(KeyModifiers::CONTROL);
    let shift = m.modifiers.contains(KeyModifiers::SHIFT);
    let zoomed = !app.ui.zoom_fit;
    let s = app.viewport.scale_px_per_pt.max(1e-6);
    let step = 24.;
    match m.kind {
        Drag(_) | Up(_) if app.manip.drag == Some(DragKind::Pan) => {
            let (start, from, k) = PAN.get();
            app.ui.pan_pt = [
                from[0] + (px[0] - start[0]) * k[0],
                from[1] + (px[1] - start[1]) * k[1],
            ];
            place(app);
            if matches!(m.kind, Up(_)) {
                app.manip.drag = None;
                HAND.set(false);
            }
        }
        ScrollUp | ScrollDown if ctrl && canvas => {
            zoom_at(app, px, if m.kind == ScrollUp { 1.1 } else { 1. / 1.1 })
        }
        ScrollUp | ScrollDown if zoomed && canvas => {
            let d = if m.kind == ScrollUp { -step } else { step };
            pan_by(app, usize::from(!shift), d);
        }
        ScrollLeft | ScrollRight if zoomed && canvas => {
            pan_by(app, 0, if m.kind == ScrollLeft { -step } else { step })
        }
        Down(MouseButton::Middle) if zoomed && canvas => begin_pan(app, px, [-1. / s; 2]),
        Down(MouseButton::Left) if zoomed && hit == Some(StudioHit::CanvasScrollbarH) => {
            let w = app.viewport.slide_w_pt / app.viewport.canvas_px[2].max(1.);
            begin_pan(app, px, [w, 0.]);
        }
        Down(MouseButton::Left) if zoomed && hit == Some(StudioHit::CanvasScrollbarV) => {
            let h = app.viewport.slide_h_pt / app.viewport.canvas_px[3].max(1.);
            begin_pan(app, px, [0., h]);
        }
        Down(MouseButton::Left) if zoomed && canvas && HAND.get() => {
            begin_pan(app, px, [-1. / s; 2])
        }
        _ => return None,
    }
    Some(true)
}

/// A handle of the single selection under `pt`: a table border, a yellow
/// adjustment handle, a freeform point or a connector end.
fn grab(
    app: &mut StudioApp,
    shapes: &[ShapeNode],
    ids: &BTreeSet<u32>,
    pt: Pt,
    radius: f32,
) -> Result<Option<DragKind>> {
    let nodes = flat(shapes);
    let mut chosen = nodes.into_iter().filter(|s| ids.contains(&s.id));
    let (Some(node), None) = (chosen.next(), chosen.next()) else {
        return Ok(None);
    };
    let Some(x) = transform(node) else {
        return Ok(None);
    };
    let reach = radius / app.viewport.scale_px_per_pt.max(1e-6);
    let near = |q: Pt| (q[0] - pt[0]).hypot(q[1] - pt[1]) <= reach;
    let frame = Frame::new(&x);
    Ok(match &node.kind {
        ShapeKind::GraphicFrame(GraphicFrameKind::Table(_)) => {
            let tol = border_tolerance(app);
            let found = border_at(
                app.ensure_scene(app.ui.selected_slide_id)?,
                node.id,
                pt,
                tol,
            );
            found.map(|(kind, size)| {
                BORDER.set(size);
                kind
            })
        }
        ShapeKind::Shape {
            geom: Some(ShapeGeom::Preset { name, av_lst }),
            ..
        } => adjust_points(name, av_lst, frame.w, frame.h)
            .into_iter()
            .position(|q| near(map(frame.tx, q)))
            .map(DragKind::AdjustHandle),
        ShapeKind::Shape {
            geom: Some(ShapeGeom::Custom { .. }),
            ..
        } if POINTS.get() == Some(node.id) => vertices(node)
            .into_iter()
            .find(|&(_, _, q)| near(map(frame.tx, q)))
            .map(|(path, i, _)| DragKind::Vertex(path, i)),
        ShapeKind::Connector { .. } if !node.locks.no_move => {
            let [a, b] = ends(&x);
            (near(a) || near(b)).then_some(DragKind::ConnectorEnd { start: near(a) })
        }
        _ => None,
    })
}

/// Border reach: 4px, or half a terminal cell since clicks arrive at cell centers.
fn border_tolerance(app: &StudioApp) -> Pt {
    let s = app.viewport.scale_px_per_pt.max(1e-6);
    let (w, h) = app.ui.last_cell_px;
    [(w as f32 / 2.).max(4.) / s, (h as f32 / 2.).max(4.) / s]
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
    if app.ui.format_painter == FormatPainterMode::Off {
        PAINTER.set(None);
    }
    if let Some(done) = viewport(app, m, hit, pixel) {
        return Ok(done);
    }
    let canvas = matches!(
        hit,
        Some(
            StudioHit::CanvasShape(_)
                | StudioHit::CanvasStage
                | StudioHit::Placeholder(_)
                | StudioHit::TableCell(..)
        )
    );
    if matches!(app.manip.drag, Some(DragKind::DrawShape(_))) && app.manip.anchor_pt[0].is_nan() {
        // An armed shape tool waits for the press that starts the outline.
        return Ok(match m.kind {
            Down(Left) if canvas => {
                app.manip.anchor_pt = pt;
                app.manip.current_pt = pt;
                true
            }
            Down(_) => {
                app.manip.drag = None;
                false
            }
            _ => false,
        });
    }
    if let Some(draft) = &app.manip.text_draft {
        if keeps_draft(hit) {
            if let (Down(Left), Some(StudioHit::Action(id) | StudioHit::MiniToolbarAction(id))) =
                (m.kind, hit)
            {
                app.perform_action(id);
                return Ok(true);
            }
            return Ok(false);
        }
        if !matches!(m.kind, Down(Left | Right) | Drag(Left)) {
            return Ok(false);
        }
        let id = draft.shape_id;
        let anchor = draft.selection.map_or(app.editor.caret, |(a, _)| a);
        let cell = app.ui.table_cell;
        let tol = border_tolerance(app);
        let scene = app.ensure_scene(slide)?;
        if let (Down(Left), Some(_)) = (m.kind, cell) {
            // A border just outside the edited cell resizes the table.
            let own = hit_cell(scene, id, pt) == cell;
            if let Some((kind, size)) = border_at(scene, id, pt, tol).filter(|_| !own) {
                finish_text(app, true)?;
                select(app, [id]);
                BORDER.set(size);
                app.manip.drag = Some(kind);
                app.manip.anchor_pt = pt;
                app.manip.current_pt = pt;
                return Ok(true);
            }
        }
        let text_ui = app.text_ui;
        let scene = app.ensure_scene(slide)?;
        let same = match hit {
            Some(StudioHit::CanvasShape(other)) => other == id && cell.is_none(),
            Some(StudioHit::TableCell(i, r, c)) => cell == Some((i, r, c)),
            Some(StudioHit::Placeholder(_)) if text_ui => false,
            Some(StudioHit::CanvasStage | StudioHit::Placeholder(_)) => {
                hit_test_shape(scene, pt) == Some(id) && hit_cell(scene, id, pt) == cell
            }
            _ => false,
        };
        if m.kind == Down(Right) || (m.kind == Down(Left) && !same) {
            let next_guide = match hit {
                Some(StudioHit::Placeholder(i)) if m.kind == Down(Left) => {
                    let _ = scene;
                    super::text_ui::deck_placeholder_guide(app.session.deck(), slide, i)
                }
                _ => None,
            };
            finish_text(app, true)?;
            if let Some(guide) = next_guide {
                begin_placeholder(app, &guide)?;
                return Ok(true);
            }
        } else {
            let other = match hit {
                Some(StudioHit::TableCell(i, r, c)) if i == id => Some((r, c)),
                _ => scene
                    .table_cells
                    .iter()
                    .any(|c| c.shape_id == id)
                    .then(|| hit_cell(scene, id, pt).map(|(_, r, c)| (r, c)))
                    .flatten(),
            };
            if let (Some((_, r0, c0)), Some((r1, c1)), Drag(Left)) = (cell, other, m.kind) {
                if (r0, c0) != (r1, c1) {
                    // Leaving the cell turns the drag into a cell-range selection.
                    finish_text(app, true)?;
                    select(app, [id]);
                    app.ui.table_cell = Some((id, r0, c0));
                    app.ui.table_selection = Some((id, (r0, c0), (r1, c1)));
                    app.manip.drag = Some(DragKind::TableCellSelect(id, r0, c0));
                    return Ok(true);
                }
            }
            let at = if text_ui {
                let _ = scene;
                app.hits
                    .find_rect(|h| *h == StudioHit::ModalInput)
                    .map(|field| app.editor.drag_offset(&app.draft, field, pos.x, pos.y))
            } else {
                caret_at(scene, id, cell, pt)
            };
            if let Some(at) = at {
                let clicks = if m.kind == Down(Left) {
                    app.clicks.record(pos)
                } else {
                    ClickKind::Single
                };
                app.editor.flush();
                let at = app.draft.floor_char_boundary(at);
                let span = match clicks {
                    ClickKind::Double => Some(word_at(&app.draft, at)),
                    ClickKind::Triple => Some(paragraph_span(&app.draft, at)),
                    _ => None,
                };
                app.editor.caret = span.map_or(at, |(_, end)| end);
                if let Some(d) = &mut app.manip.text_draft {
                    d.selection = match span {
                        Some(span) => Some(span),
                        None => (shift || m.kind == Drag(Left)).then_some((anchor, at)),
                    };
                }
            }
            return Ok(true);
        }
    }
    if let Some(kind) = app.manip.drag {
        if matches!(m.kind, Drag(Left) | Up(Left)) {
            if m.kind == Drag(Left) {
                MINI.set(false);
            }
            drag(app, kind, pt, m.modifiers, m.kind == Up(Left))?;
            return Ok(true);
        }
    }
    if m.kind == Down(Right) {
        if let Some(StudioHit::FilmstripSlide(id)) = hit {
            app.select_slide(id);
            app.ui.table_cell = None;
            app.toggle_menu(super::RibbonPopover::ContextMenu {
                x: m.column,
                y: m.row,
                slide_index: Some(app.current_slide_index()),
            });
            return Ok(true);
        }
    }
    if !matches!(m.kind, Down(Left | Right)) || !canvas {
        return Ok(false);
    }
    MINI.set(false);
    if m.kind == Down(Left) {
        app.ui.table_selection = None;
    }
    let mut ids = selection(app);
    let mut active = app.ui.selected_shape_id;
    let double = app.clicks.record(pos).is_double();
    let shapes = app.session.deck().shapes(slide)?;
    let radius = ((w as f32).hypot(h as f32) / 2.).max(7.);
    if m.kind == Down(Left) && !app.text_ui {
        if let Some(kind) = grab(app, &shapes, &ids, pt, radius)? {
            app.manip.drag = Some(kind);
            app.manip.anchor_pt = pt;
            app.manip.current_pt = pt;
            return Ok(true);
        }
    }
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
            let chosen: Vec<&ShapeNode> = flat(&shapes)
                .into_iter()
                .filter(|s| ids.contains(&s.id))
                .collect();
            let frame = match chosen.len() {
                0 => None,
                1 => transform(chosen[0]),
                _ => union(&shapes, &ids).map(frame_of),
            };
            if let Some(x) = frame.filter(|_| m.kind == Down(Left)) {
                // A terminal reports cell centers, even for a click on a tiny square.
                let no_rot = chosen.len() > 1 || chosen.iter().any(|s| s.locks.no_rot);
                let no_resize = chosen.iter().any(|s| s.locks.no_resize);
                kind = Frame::new(&x)
                    .hit(pt, app.viewport.scale_px_per_pt, radius)
                    .filter(|k| match k {
                        DragKind::Rotate => !no_rot,
                        DragKind::Resize(_) => !no_resize,
                        _ => true,
                    });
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
    let top = raw.and_then(|child| shapes.iter().find(|s| owns(s, child)));
    let group = app
        .ui
        .group_edit_id
        .filter(|g| top.is_some_and(|t| t.id == *g));
    if group.is_none() && kind.is_none() {
        app.ui.group_edit_id = None;
    }
    let member = |t: &ShapeNode| match (&t.kind, raw) {
        (ShapeKind::Group { children, .. }, Some(child)) => children
            .iter()
            .find(|c| owns(c, child))
            .filter(|c| !c.locks.no_select)
            .map(|c| c.id),
        _ => None,
    };
    // Inside an entered group a click picks its member.
    let id = match (group, top) {
        (Some(_), Some(t)) => member(t),
        (None, Some(t)) if !t.locks.no_select => Some(t.id),
        _ => None,
    };
    let enter = top.filter(|_| group.is_none()).and_then(member);
    let found = raw.and_then(|r| flat(&shapes).into_iter().find(|s| s.id == r).cloned());
    let custom = id.and_then(|id| flat(&shapes).into_iter().find(|s| s.id == id).cloned());
    if id != POINTS.get() {
        POINTS.set(None);
    }
    if let (Down(Left), None, Some(id)) = (m.kind, kind, id) {
        if app.ui.format_painter != FormatPainterMode::Off {
            paint_format(app, id)?;
            app.clicks.reset();
            return Ok(true);
        }
    }
    app.ui.table_cell = match (hit, raw) {
        (Some(StudioHit::TableCell(i, r, c)), _) => Some((i, r, c)),
        (_, Some(i)) if !app.text_ui && kind.is_none() && !shift && group.is_none() => {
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
            app.toggle_menu(super::RibbonPopover::ContextMenu {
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
            let target = raw.unwrap();
            let again = double && !shift && ids.len() == 1 && active == Some(id);
            if let (true, Some(child)) = (again, enter) {
                app.ui.group_edit_id = Some(id);
                app.ui.table_cell = None;
                select(app, [child]);
                app.clicks.reset();
                return Ok(true);
            }
            let freeform = custom.is_some_and(|s| {
                matches!(
                    s.kind,
                    ShapeKind::Shape {
                        geom: Some(ShapeGeom::Custom { .. }),
                        ..
                    }
                )
            });
            if again && freeform && POINTS.get() != Some(id) {
                POINTS.set(Some(id));
                app.clicks.reset();
                return Ok(true);
            }
            if !shift
                && (app.ui.table_cell.is_some()
                    || (again
                        && found
                            .as_ref()
                            .is_some_and(|s| matches!(s.kind, ShapeKind::Shape { .. }))))
            {
                begin_text(app, target, (!app.text_ui).then_some(pt))?;
                return Ok(true);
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
    MINI.set(kind == Some(DragKind::Move) && ids.len() == 1 && !app.text_ui);
    app.ui.selected_shape_id = active;
    let text_move = app.text_ui
        && m.kind == Down(Left)
        && kind == Some(DragKind::Move)
        && !app.read_only
        && found.is_some_and(|s| !s.locks.no_move);
    let anchor = if text_move { text_pt(app, pos) } else { pt };
    app.manip = super::DirectManipState {
        selected_ids: ids,
        drag: if app.text_ui && !text_move {
            None
        } else {
            kind
        },
        anchor_pt: anchor,
        current_pt: anchor,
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
            let handled = if let Event::Mouse(m) = event {
                mouse(app, *m)?
            } else {
                text_input(app, event)?;
                true
            };
            settle_typing(app);
            // Typing redraws only the slide; the chrome around it stays.
            if let Event::Key(k) = event {
                if matches!(k.code, Char(_) | Backspace)
                    && !k
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                {
                    app.mark_dirty_preserve_hits(super::geom::DirtySlots::CANVAS);
                }
            }
            return Ok(handled);
        }
        EditMode::Normal => {}
        _ => return Ok(false),
    }
    if let Event::Mouse(m) = event {
        if selection_pane::chevron_click(app, *m) {
            return Ok(true);
        }
        if let (MouseEventKind::Down(MouseButton::Left), Some(StudioHit::FilmstripSlide(id))) =
            (m.kind, app.hits.hit(m.column, m.row))
        {
            let ctrl = m.modifiers.contains(KeyModifiers::CONTROL);
            let shift = m.modifiers.contains(KeyModifiers::SHIFT);
            if ctrl || shift {
                selection_pane::click_slide(app, id, ctrl, shift);
                return Ok(true);
            }
            app.ui.selected_slide_ids.clear();
        }
    }
    match app.ui.view_mode {
        ViewMode::SlideSorter => return selection_pane::sorter_event(app, event),
        ViewMode::SlideMaster => return master_event(app, event),
        ViewMode::Normal | ViewMode::Focus => {}
    }
    if let Some(done) = extras(app, event)? {
        return Ok(done);
    }
    if let Event::Key(k) = event {
        MINI.set(false);
        HAND.set(k.code == Char(' ') && k.modifiers.is_empty() && !app.ui.zoom_fit);
        if HAND.get() {
            return Ok(true);
        }
        if k.code == Esc {
            POINTS.set(None);
            if matches!(app.manip.drag, Some(DragKind::DrawShape(_))) {
                app.manip.drag = None;
                return Ok(true);
            }
        }
    }
    match event {
        Event::Paste(s) => clipboard::paste_text_box(app, s)?,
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
                    .filter(|s| ids.contains(&s.id) && !s.locks.no_move)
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
            Delete => app.execute(ActionId::DeleteSlide, false)?,
            _ => return Ok(false),
        },
        _ => return Ok(false),
    }
    Ok(true)
}

pub fn handle_event(app: &mut StudioApp, event: &Event) -> Option<InputOutcome> {
    let typing = !matches!(app.ui.edit_mode, EditMode::Normal);
    let routed = route(app, event);
    // Terminal text pasted on the canvas or into an open editor ends a pending slide move, like
    // every paste.
    if matches!(event, Event::Paste(s) if !s.is_empty())
        && routed.as_ref().is_ok_and(|done| *done || typing)
    {
        clipboard::cancel_slide_move();
    }
    match routed {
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
    if let Some(pre) = view
        .preedit
        .as_deref()
        .filter(|p| !p.is_empty() && view.draft[..at].ends_with(*p))
    {
        // Underline the composing syllable where it sits, rotated with the shape.
        let from = at - pre.len();
        for g in glyphs.iter().filter(|g| g.start < at && g.end > from) {
            let y = g.top + g.height - 1.;
            surf.draw_line(
                project([g.x, y]),
                project([g.right, y]),
                1.5,
                view.palette.accent,
            );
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
    let drawing =
        matches!(state.drag, Some(DragKind::DrawShape(_))) && !state.anchor_pt[0].is_nan();
    if state.drag == Some(DragKind::Marquee) || drawing {
        let r = Bounds::new(local(view, state.anchor_pt), local(view, state.current_pt));
        let rect = [r.lo[0], r.lo[1], r.hi[0] - r.lo[0], r.hi[1] - r.lo[1]];
        surf.fill_rect(rect, [52, 139, 255, 44]);
        surf.stroke_rounded_rect(rect, 0., if drawing { 1.5 } else { 1. }, accent);
    }
    if !single && state.text_draft.is_none() {
        let union = scene
            .hit_bounds
            .iter()
            .filter(|b| state.selected_ids.contains(&b.shape_id))
            .map(|b| {
                let [_, _, w, h] = b.local_rect_pt;
                let own = Frame {
                    tx: matrix(b.transform),
                    w,
                    h,
                };
                state
                    .previews
                    .get(&b.shape_id)
                    .map_or(own, Frame::new)
                    .bounds()
            })
            .reduce(Bounds::union);
        if let Some(u) = union {
            let frame = Frame::new(&frame_of(u));
            let handle = |h| local(view, frame.handle(h));
            if let Some(outline) = polygon([NW, NE, SE, SW].map(handle)) {
                surf.stroke_path(&outline, 1., accent);
            }
            for h in HANDLES {
                let [x, y] = handle(h).map(f32::round);
                surf.fill_rect([x - 4., y - 4., 8., 8.], accent);
                surf.fill_rect([x - 2., y - 2., 4., 4.], [255; 4]);
            }
        }
    }
    if let Some((id, (r0, c0), (r1, c1))) = view.ui.table_selection {
        let (rows, cols) = (r0.min(r1)..=r0.max(r1), c0.min(c1)..=c0.max(c1));
        for c in scene
            .table_cells
            .iter()
            .filter(|c| c.shape_id == id && rows.contains(&c.row) && cols.contains(&c.col))
        {
            let [x, y, w, h] = c.rect_pt;
            let corners = [[x, y], [x + w, y], [x + w, y + h], [x, y + h]]
                .map(|p| local(view, map(matrix(c.transform), p)));
            if let Some(path) = polygon(corners) {
                surf.fill_path(&path, [54, 140, 255, 60]);
            }
        }
    }
    if let Some(g) = view.ui.group_edit_id {
        if let Some(b) = scene.hit_bounds.iter().find(|b| b.shape_id == g) {
            let [_, _, w, h] = b.local_rect_pt;
            let frame = Frame {
                tx: matrix(b.transform),
                w,
                h,
            };
            let c = [NW, NE, SE, SW, NW].map(|h| local(view, frame.handle(h)));
            for edge in c.windows(2) {
                dashed(surf, edge[0], edge[1], accent);
            }
        }
    }
    if single && state.text_draft.is_none() {
        if let Some(node) = view
            .ui
            .selected_shape_id
            .and_then(|id| view_shape(view, id))
        {
            paint_handles(view, scene, surf, &node);
        }
    }
}

fn dashed(surf: &mut PixelSurface<'_>, a: Pt, b: Pt, color: [u8; 4]) {
    let len = (b[0] - a[0]).hypot(b[1] - a[1]);
    let at = |s: f32| {
        [
            a[0] + (b[0] - a[0]) * s / len,
            a[1] + (b[1] - a[1]) * s / len,
        ]
    };
    let mut t = 0.;
    while t < len {
        surf.draw_line(at(t), at((t + 5.).min(len)), 1.5, color);
        t += 9.;
    }
}

/// Yellow adjustment handles, freeform points, connector ends and table border grips.
fn paint_handles(
    view: &StudioFrameView<'_>,
    scene: &SlideScene,
    surf: &mut PixelSurface<'_>,
    node: &ShapeNode,
) {
    let state = view.manip;
    let accent = view.palette.accent;
    let Some(x) = state
        .previews
        .get(&node.id)
        .copied()
        .or_else(|| transform(node))
    else {
        return;
    };
    let frame = Frame::new(&x);
    match &node.kind {
        ShapeKind::Shape {
            geom: Some(ShapeGeom::Preset { name, av_lst }),
            ..
        } => {
            for (i, q) in adjust_points(name, av_lst, frame.w, frame.h)
                .into_iter()
                .enumerate()
            {
                let p = match state.drag {
                    Some(DragKind::AdjustHandle(j)) if i == j => state.current_pt,
                    _ => map(frame.tx, q),
                };
                let [x, y] = local(view, p);
                surf.fill_circle(x, y, 5., [60, 48, 0, 255]);
                surf.fill_circle(x, y, 4., [255, 204, 0, 255]);
            }
        }
        ShapeKind::Shape {
            geom: Some(ShapeGeom::Custom { .. }),
            ..
        } if POINTS.get() == Some(node.id) => {
            for (_, _, q) in vertices(node) {
                let [x, y] = local(view, map(frame.tx, q)).map(f32::round);
                surf.fill_rect([x - 3., y - 3., 6., 6.], [20, 20, 20, 255]);
                surf.fill_rect([x - 2., y - 2., 4., 4.], [255; 4]);
            }
        }
        ShapeKind::Connector { .. } => {
            for p in ends(&x) {
                let [x, y] = local(view, p);
                surf.fill_circle(x, y, 5., accent);
                surf.fill_circle(x, y, 3., [255; 4]);
            }
        }
        ShapeKind::GraphicFrame(GraphicFrameKind::Table(_)) => {
            // Grips outside the top and left edges mark the draggable borders.
            let Some((tx, [xs, ys])) = table_lines(scene, node.id) else {
                return;
            };
            let s = view.viewport.scale_px_per_pt.max(1e-6);
            let grip = 6. / s;
            for &cx in &xs[1..] {
                let a = local(view, map(tx, [cx, ys[0] - grip]));
                let b = local(view, map(tx, [cx, ys[0]]));
                surf.draw_line(a, b, 2., accent);
            }
            for &cy in &ys[1..] {
                let a = local(view, map(tx, [xs[0] - grip, cy]));
                let b = local(view, map(tx, [xs[0], cy]));
                surf.draw_line(a, b, 2., accent);
            }
        }
        _ => {}
    }
}

/// Thumbs along the bottom and right canvas edges while the zoomed slide overflows.
fn paint_scrollbars(
    view: &StudioFrameView<'_>,
    surf: &mut PixelSurface<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    if view.ui.zoom_fit {
        return;
    }
    let vp = view.viewport;
    let area = view.layout.canvas;
    for axis in 0..2 {
        let (start, size) = (vp.canvas_px[axis], vp.canvas_px[axis + 2]);
        let (from, total) = (vp.slide_rect_px[axis], vp.slide_rect_px[axis + 2]);
        if total <= size + 0.5 {
            continue;
        }
        let len = (size * size / total).clamp(12f32.min(size), size);
        let pos = ((start - from) / total * size).clamp(0., size - len);
        let (rect, cells, hit) = if axis == 0 {
            (
                [pos, vp.canvas_px[3] - 6., len, 4.],
                Rect::new(area.x, area.bottom() - 1, area.width, 1),
                StudioHit::CanvasScrollbarH,
            )
        } else {
            (
                [vp.canvas_px[2] - 6., pos, 4., len],
                Rect::new(area.right() - 1, area.y, 1, area.height),
                StudioHit::CanvasScrollbarV,
            )
        };
        surf.fill_rounded_rect(rect, 2., view.palette.border_strong);
        hits.push(cells, hit);
    }
}

const MINI_ACTIONS: [ActionId; 9] = {
    use ActionId::*;
    [
        ToggleBold,
        ToggleItalic,
        ToggleUnderline,
        FontSizeUp,
        FontSizeDown,
        TextColor,
        ShapeFill,
        ToggleBullets,
        FormatPainter,
    ]
};

/// Common formatting above a text selection or a shape picked with the mouse.
fn paint_mini_toolbar(
    view: &StudioFrameView<'_>,
    scene: &SlideScene,
    slot: &mut chrome::Slot<'_, '_>,
) {
    let id = match &view.manip.text_draft {
        Some(d) if d.selection.is_some_and(|(a, b)| a != b) => d.shape_id,
        None if MINI.get()
            && view.manip.drag.is_none()
            && view.manip.selected_ids.len() == 1
            && !view.text_ui =>
        {
            match view.ui.selected_shape_id {
                Some(id) => id,
                None => return,
            }
        }
        _ => return,
    };
    let Some(b) = scene.hit_bounds.iter().find(|b| b.shape_id == id) else {
        return;
    };
    let [_, _, w, h] = b.local_rect_pt;
    let bounds = Frame {
        tx: matrix(b.transform),
        w,
        h,
    }
    .bounds();
    let (cw, ch) = (
        f32::from(view.cell_px.0.max(1)),
        f32::from(view.cell_px.1.max(1)),
    );
    let [l, t] = view.viewport.pt_to_px(bounds.lo);
    let bottom = view.viewport.pt_to_px(bounds.hi)[1];
    let area = view.layout.canvas;
    let width = (3 * MINI_ACTIONS.len() as u16).min(area.width);
    let col =
        ((l / cw).max(0.) as u16).clamp(area.x, area.right().saturating_sub(width).max(area.x));
    let above = (t / ch).max(0.) as u16;
    let row = if above >= area.y + 2 {
        above - 2
    } else {
        ((bottom / ch).max(0.) as u16 + 1).clamp(area.y, area.bottom().saturating_sub(1))
    };
    let rect = Rect::new(col, row, width, 1);
    let ink = view.palette.ink;
    slot.tile(view, rect, |bar| {
        bar.ctx
            .surf
            .fill_rounded_rect(bar.px(rect), 6., view.palette.surface_elevated);
        for (i, id) in MINI_ACTIONS.into_iter().enumerate() {
            let r = Rect::new(rect.x + 3 * i as u16, rect.y, 3, 1);
            if r.right() > rect.right() {
                break;
            }
            bar.register(r, StudioHit::MiniToolbarAction(id));
            match id {
                ActionId::FontSizeUp => bar.center(r, "A+", ink, UiFontRole::Secondary),
                ActionId::FontSizeDown => bar.center(r, "A-", ink, UiFontRole::Secondary),
                _ => {
                    let [x, y, w, h] = bar.px(r);
                    let s = w.min(h);
                    let icon = [x + (w - s) / 2., y + (h - s) / 2., s, s];
                    super::icons::paint_action_icon(bar.ctx.surf, icon, id, ink);
                }
            }
        }
    });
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
    paint_canvas_stage_inner(view, scene, media, fonts, swash, None, surf, hits)
}

#[expect(clippy::too_many_arguments, reason = "plus the canvas cache")]
pub(super) fn paint_canvas_stage_cached(
    view: &StudioFrameView<'_>,
    scene: &SlideScene,
    media: &mut MediaCache,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    cache: &mut super::geom::CanvasRasterCache,
    surf: &mut PixelSurface<'_>,
    hits: &mut HitMap<StudioHit>,
) -> Option<(u16, u16)> {
    paint_canvas_stage_inner(view, scene, media, fonts, swash, Some(cache), surf, hits)
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared cached/uncached entry point"
)]
fn paint_canvas_stage_inner(
    view: &StudioFrameView<'_>,
    scene: &SlideScene,
    media: &mut MediaCache,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    cache: Option<&mut super::geom::CanvasRasterCache>,
    surf: &mut PixelSurface<'_>,
    hits: &mut HitMap<StudioHit>,
) -> Option<(u16, u16)> {
    if view.manip.text_draft.is_some() || popovers::active(view) {
        // Both editors paint their own caret in place of the legacy strip.
        let base = StudioFrameView {
            draw_inline_strip: false,
            deck_title: view.deck_title.clone(),
            active_notes: view.active_notes.clone(),
            active_layout_name: view.active_layout_name.clone(),
            toast: view.toast.clone(),
            preedit: view.preedit.clone(),
            styles: view.styles.clone(),
            ..*view
        };
        match cache {
            Some(c) => {
                chrome::paint_canvas_stage_cached(&base, scene, media, fonts, swash, c, surf, hits)
            }
            None => chrome::paint_canvas_stage(&base, scene, media, fonts, swash, surf, hits),
        }
    } else {
        match cache {
            Some(c) => {
                chrome::paint_canvas_stage_cached(view, scene, media, fonts, swash, c, surf, hits)
            }
            None => chrome::paint_canvas_stage(view, scene, media, fonts, swash, surf, hits),
        }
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
        paint_scrollbars(view, surf, hits);
        paint_overlays(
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
    }
    let cursor = view
        .manip
        .text_draft
        .as_ref()
        .and_then(|draft| paint_text(view, scene, surf, draft));
    let mut slot = chrome::Slot {
        area,
        surf,
        fonts,
        swash,
        hits,
    };
    if !popovers::active(view) {
        paint_mini_toolbar(view, scene, &mut slot);
    }
    if view.manip.text_draft.is_some() {
        return cursor;
    }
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

// ---------------------------------------------------------------- Slide master

thread_local! {
    /// The master shape a drag started on, with its frame at the press.
    static MASTER_DRAG: std::cell::Cell<Option<(u32, Transform2D)>> =
        const { std::cell::Cell::new(None) };
}

fn master_shapes(app: &mut StudioApp) -> Vec<ShapeNode> {
    app.prepare_master_part(false);
    let cache = app.master_shapes_cache.as_ref();
    cache.map(|c| c.2.clone()).unwrap_or_default()
}

fn master_event(app: &mut StudioApp, event: &Event) -> Result<bool> {
    let Some(part) = app.ui.master_part.clone() else {
        return Ok(false);
    };
    match event {
        Event::Mouse(m) => master_mouse(app, &part, *m),
        Event::Key(k) => master_key(app, &part, *k),
        _ => Ok(false),
    }
}

fn master_mouse(app: &mut StudioApp, part: &str, m: MouseEvent) -> Result<bool> {
    use MouseButton::Left;
    use MouseEventKind::{Down, Drag, Up};
    let pos = Position::new(m.column, m.row);
    let canvas = app.layout.canvas;
    let (w_pt, h_pt) = selection_pane::slide_pt(app.session.deck());
    let (cw, ch) = app.ui.last_cell_px;
    let vp = selection_pane::master_viewport(canvas, (cw, ch), w_pt, h_pt);
    let pt = vp.px_to_pt([
        (f32::from(pos.x) + 0.5) * f32::from(cw),
        (f32::from(pos.y) + 0.5) * f32::from(ch),
    ]);
    match m.kind {
        Down(Left) => {
            if !canvas.contains(pos) || pos.y == canvas.y || app.hits.hit(pos.x, pos.y).is_some() {
                return Ok(false);
            }
            let shapes = master_shapes(app);
            let ids = selection(app);
            // A handle of the selected shape wins over the shapes beneath it.
            let handle = shapes
                .iter()
                .filter(|s| ids.len() == 1 && ids.contains(&s.id) && !s.locks.no_resize)
                .find_map(|s| {
                    let x = transform(s)?;
                    match Frame::new(&x).hit(pt, vp.scale_px_per_pt, 7.)? {
                        kind @ DragKind::Resize(_) => Some((s.id, x, Some(kind))),
                        _ => None,
                    }
                });
            let target = handle.or_else(|| {
                shapes
                    .iter()
                    .rev()
                    .filter(|s| !s.locks.no_select)
                    .find_map(|s| {
                        let x = transform(s)?;
                        let b = Frame::new(&x).bounds();
                        let inside = (b.lo[0]..=b.hi[0]).contains(&pt[0])
                            && (b.lo[1]..=b.hi[1]).contains(&pt[1]);
                        // A locked shape is selected but stays put.
                        let kind = (!s.locks.no_move).then_some(DragKind::Move);
                        inside.then_some((s.id, x, kind))
                    })
            });
            select(app, target.map(|t| t.0));
            app.manip.previews.clear();
            MASTER_DRAG.set(None);
            if let Some((id, x, Some(kind))) = target.filter(|_| !app.read_only) {
                app.manip.drag = Some(kind);
                app.manip.anchor_pt = pt;
                app.manip.current_pt = pt;
                MASTER_DRAG.set(Some((id, x)));
            }
            Ok(true)
        }
        Drag(Left) | Up(Left) => {
            let (Some(kind @ (DragKind::Move | DragKind::Resize(_))), Some((id, x))) =
                (app.manip.drag, MASTER_DRAG.get())
            else {
                return Ok(false);
            };
            let [ax, ay] = app.manip.anchor_pt;
            let delta = [pt[0] - ax, pt[1] - ay];
            let next = match kind {
                DragKind::Resize(h) => {
                    resize(x, h, delta, m.modifiers.contains(KeyModifiers::SHIFT))
                }
                _ => translate(x, delta),
            };
            app.manip.current_pt = pt;
            if m.kind == Up(Left) {
                app.manip.drag = None;
                app.manip.previews.clear();
                MASTER_DRAG.set(None);
                if next != x {
                    commit_master(app, part, id, next, "Move")?;
                }
            } else {
                app.manip.previews.insert(id, next);
                app.mark_dirty_preserve_hits(DirtySlots::CANVAS);
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Write one master shape's new frame back to its part.
fn commit_master(
    app: &mut StudioApp,
    part: &str,
    id: u32,
    xfrm: Transform2D,
    label: &str,
) -> Result<()> {
    let shapes = master_shapes(app);
    let found = flat(&shapes).into_iter().find(|s| s.id == id).cloned();
    let mut node = found.context("Shape not found")?;
    node.raw_xfrm = Some(xfrm);
    node.effective_xfrm = Some(xfrm);
    let edit = PptxEdit::UpdateMasterLayout {
        part: part.into(),
        name: None,
        background: None,
        shapes: vec![node],
    };
    app.apply_labeled_edits(&[edit], Some(label), None)?;
    select(app, [id]);
    Ok(())
}

fn master_key(app: &mut StudioApp, part: &str, k: KeyEvent) -> Result<bool> {
    use KeyCode::*;
    match k.code {
        Left | Right | Up | Down
            if !k
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            let Some(&id) = selection(app).first() else {
                return Ok(false);
            };
            ensure!(!app.read_only, "writes disabled by --read-only");
            let shapes = master_shapes(app);
            let shape = flat(&shapes).into_iter().find(|s| s.id == id).cloned();
            let shape = shape.context("Shape not found")?;
            ensure!(!shape.locks.no_move, "The shape is locked");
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
            let x = transform(&shape).unwrap_or_default();
            commit_master(app, part, id, translate(x, delta), "Nudge")?;
            Ok(true)
        }
        PageUp | PageDown => {
            let entries = super::filmstrip::master_parts(app.session.deck());
            let cur = entries.iter().position(|e| e.part == part).unwrap_or(0);
            let next = if k.code == PageUp {
                cur.saturating_sub(1)
            } else {
                (cur + 1).min(entries.len().saturating_sub(1))
            };
            selection_pane::open_master_part(app, next);
            Ok(true)
        }
        Esc if !selection(app).is_empty() => {
            select(app, Vec::new());
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Dashed placeholder outlines and the selection frame on the master canvas.
pub(super) fn paint_master_marks(
    view: &StudioFrameView<'_>,
    vp: &SlideViewport,
    origin: Pt,
    surf: &mut PixelSurface<'_>,
) {
    use ResizeHandle::*;
    let Some(shapes) = view.master_shapes else {
        return;
    };
    let to = |p: Pt| {
        let [x, y] = vp.pt_to_px(p);
        [x - origin[0], y - origin[1]]
    };
    let accent = view.palette.accent;
    for s in shapes {
        let preview = view.manip.previews.get(&s.id).copied();
        let Some(x) = preview.or_else(|| transform(s)) else {
            continue;
        };
        let frame = Frame::new(&x);
        let corners = [NW, NE, SE, SW].map(|h| to(frame.handle(h)));
        if s.placeholder.is_some() {
            for i in 0..4 {
                dashed(surf, corners[i], corners[(i + 1) % 4], [99, 112, 130, 220]);
            }
        }
        if !view.manip.selected_ids.contains(&s.id) {
            continue;
        }
        if let Some(outline) = polygon(corners) {
            surf.stroke_path(&outline, 1.5, accent);
        }
        for h in HANDLES {
            let [hx, hy] = to(frame.handle(h)).map(f32::round);
            surf.fill_rect([hx - 4., hy - 4., 8., 8.], accent);
            surf.fill_rect([hx - 2., hy - 2., 4., 4.], [255; 4]);
        }
    }
}

// ---------------------------------------------------------------- Rulers, guides and ink

/// Ruler, guide and ink gestures and the text view's frame handles; None
/// leaves the event to the shape editor.
fn extras(app: &mut StudioApp, event: &Event) -> Result<Option<bool>> {
    match event {
        Event::Mouse(m) => extra_mouse(app, *m),
        Event::Key(k) if app.text_ui => text_ui_key(app, *k),
        _ => Ok(None),
    }
}

fn extra_mouse(app: &mut StudioApp, m: MouseEvent) -> Result<Option<bool>> {
    use DragKind::{GuideH, GuideV, NewGuideH, NewGuideV};
    use MouseButton::Left;
    use MouseEventKind::{Down, Drag, Up};
    let pos = Position::new(m.column, m.row);
    let hit = app.hits.hit(pos.x, pos.y);
    let (w, h) = app.ui.last_cell_px;
    let pt = app.viewport.px_to_pt([
        (f32::from(pos.x) + 0.5) * f32::from(w),
        (f32::from(pos.y) + 0.5) * f32::from(h),
    ]);
    match (m.kind, app.manip.drag, hit) {
        (Down(Left), _, Some(StudioHit::GuideLineH(i))) => app.manip.drag = Some(GuideH(i)),
        (Down(Left), _, Some(StudioHit::GuideLineV(i))) => app.manip.drag = Some(GuideV(i)),
        (Down(Left), _, Some(StudioHit::RulerH | StudioHit::RulerV)) => {
            let vertical = hit == Some(StudioHit::RulerV);
            app.manip.drag = Some(if vertical { NewGuideV } else { NewGuideH });
            app.manip.current_pt = pt;
        }
        (
            Drag(Left) | Up(Left),
            Some(kind @ (GuideH(_) | GuideV(_) | NewGuideH | NewGuideV)),
            _,
        ) => {
            guide_drag(app, kind, pt, pos, m.kind == Up(Left));
        }
        _ if app.text_ui => return text_ui_mouse(app, m, hit),
        _ if app.ui.draw_tool != DrawTool::Select => return ink_mouse(app, m, hit, pt),
        _ => return Ok(None),
    }
    app.mark_dirty(DirtySlots::CANVAS);
    Ok(Some(true))
}

/// Move, create or (dropped off the slide) remove a guide.
fn guide_drag(app: &mut StudioApp, kind: DragKind, pt: Pt, pos: Position, release: bool) {
    let vp = app.viewport;
    let canvas = app.layout.canvas.contains(pos);
    let horizontal = matches!(kind, DragKind::GuideH(_) | DragKind::NewGuideH);
    let (v, limit) = if horizontal {
        (pt[1], vp.slide_h_pt)
    } else {
        (pt[0], vp.slide_w_pt)
    };
    let keep = canvas && (0.0..=limit).contains(&v);
    let v = (v.clamp(0., limit) * 2.).round() / 2.;
    app.manip.current_pt = pt;
    let ui = &mut app.ui;
    let list = if horizontal {
        &mut ui.guides_h_pt
    } else {
        &mut ui.guides_v_pt
    };
    match kind {
        DragKind::GuideH(i) | DragKind::GuideV(i) if i < list.len() => {
            if release && !keep {
                list.remove(i);
            } else {
                list[i] = v;
            }
        }
        DragKind::NewGuideH | DragKind::NewGuideV if release && keep => {
            list.push(v);
            ui.show_guides = true;
        }
        _ => {}
    }
    if release {
        app.manip.drag = None;
    }
}

fn ink_mouse(
    app: &mut StudioApp,
    m: MouseEvent,
    hit: Option<StudioHit>,
    pt: Pt,
) -> Result<Option<bool>> {
    use MouseButton::Left;
    use MouseEventKind::{Down, Drag, Up};
    let eraser = app.ui.draw_tool == DrawTool::Eraser;
    let inking = app.manip.drag == Some(DragKind::DrawInk);
    match m.kind {
        Down(Left)
            if matches!(
                hit,
                Some(
                    StudioHit::CanvasShape(_)
                        | StudioHit::CanvasStage
                        | StudioHit::Placeholder(_)
                        | StudioHit::TableCell(..)
                )
            ) =>
        {
            ensure!(!app.read_only, "writes disabled by --read-only");
            app.manip.drag = Some(DragKind::DrawInk);
            app.ui.draw_draft_pt = vec![pt];
            if eraser {
                erase_at(app, pt)?;
            }
        }
        Drag(Left) if inking => {
            let last = app.ui.draw_draft_pt.last();
            if eraser {
                erase_at(app, pt)?;
            } else if last.is_none_or(|l| (pt[0] - l[0]).hypot(pt[1] - l[1]) >= 1.5) {
                app.ui.draw_draft_pt.push(pt);
            }
            app.mark_dirty_preserve_hits(DirtySlots::CANVAS);
        }
        Up(Left) if inking => {
            app.manip.drag = None;
            let points = std::mem::take(&mut app.ui.draw_draft_pt);
            if !eraser && points.len() >= 2 {
                commit_ink(app, &points)?;
            }
        }
        _ => return Ok(None),
    }
    Ok(Some(true))
}

fn is_ink(s: &ShapeNode) -> bool {
    s.name.starts_with("Ink ")
        && matches!(
            &s.kind,
            ShapeKind::Shape {
                geom: Some(ShapeGeom::Custom { .. }),
                ..
            }
        )
}

/// Delete the topmost ink stroke under the eraser.
fn erase_at(app: &mut StudioApp, pt: Pt) -> Result<()> {
    let slide_id = app.ui.selected_slide_id;
    let shapes = app.session.deck().shapes(slide_id)?;
    let ink = shapes.iter().rev().filter(|s| is_ink(s)).find(|s| {
        transform(s).is_some_and(|x| {
            let b = Frame::new(&x).bounds();
            (b.lo[0] - 2.0..=b.hi[0] + 2.).contains(&pt[0])
                && (b.lo[1] - 2.0..=b.hi[1] + 2.).contains(&pt[1])
        })
    });
    if let Some(shape_id) = ink.map(|s| s.id) {
        let edit = PptxEdit::DeleteShape { slide_id, shape_id };
        app.apply_labeled_edits(&[edit], Some("Erase ink"), None)?;
    }
    Ok(())
}

/// One freeform stroke through the draft points, framed with 1 pt padding.
fn commit_ink(app: &mut StudioApp, points: &[Pt]) -> Result<()> {
    let highlighter = app.ui.draw_tool == DrawTool::Highlighter;
    let width_pt = if highlighter {
        12.
    } else {
        app.ui.draw_width_pt.max(1.5)
    };
    let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
    for p in points {
        lo = [lo[0].min(p[0]), lo[1].min(p[1])];
        hi = [hi[0].max(p[0]), hi[1].max(p[1])];
    }
    let [x0, y0] = [lo[0] - 1., lo[1] - 1.];
    let [w, h] = [hi[0] - lo[0] + 2., hi[1] - lo[1] + 2.];
    let emu = |v: f32| (v * EMU).round() as i64;
    let mut cmds = String::new();
    for (i, p) in points.iter().enumerate() {
        let tag = if i == 0 { "moveTo" } else { "lnTo" };
        let (x, y) = (emu(p[0] - x0), emu(p[1] - y0));
        cmds.push_str(&format!(r#"<a:{tag}><a:pt x="{x}" y="{y}"/></a:{tag}>"#));
    }
    let alpha = if highlighter {
        vec![ColorTransform::Alpha(43_000)]
    } else {
        vec![]
    };
    let line = LineSpec {
        width_emu: Some(emu(width_pt)),
        fill: FillSpec::Solid(ColorSpec::Srgb(app.ui.draw_color, alpha)),
        cap: Some("rnd".into()),
        join: Some(LineJoin::Round),
        ..Default::default()
    };
    let shape = ShapeNode {
        id: 0,
        name: if highlighter {
            "Ink Highlighter"
        } else {
            "Ink Pen"
        }
        .into(),
        alt_title: None,
        alt_desc: None,
        placeholder: None,
        raw_xfrm: Some(Transform2D {
            off_x: emu(x0),
            off_y: emu(y0),
            ext_cx: emu(w),
            ext_cy: emu(h),
            ..Default::default()
        }),
        effective_xfrm: None,
        xml_span: Default::default(),
        style: None,
        locks: Default::default(),
        kind: ShapeKind::Shape {
            geom: Some(ShapeGeom::Custom {
                av_lst: vec![],
                gd_lst: vec![],
                text_rect: None,
                paths: vec![CustomPath {
                    w: Some(emu(w)),
                    h: Some(emu(h)),
                    fill: Some("none".into()),
                    stroke: Some(true),
                    xml_cmds: cmds,
                }],
            }),
            fill: FillSpec::None,
            line: Some(Box::new(line)),
            effects: Default::default(),
            text: None,
        },
    };
    let edit = PptxEdit::AddShape {
        slide_id: app.ui.selected_slide_id,
        shape: Box::new(shape),
    };
    let label = if highlighter { "Highlight" } else { "Ink" };
    app.apply_labeled_edits(&[edit], Some(label), None)?;
    Ok(())
}

// ---------------------------------------------------------------- Text view frames

/// The slide point under a text-view cell, through the slide card's stage.
fn text_pt(app: &StudioApp, pos: Position) -> Pt {
    let size = &app.session.deck().summary().slide_size;
    let (w, h) = (size.cx_emu as f32, size.cy_emu as f32);
    let card = super::text_ui::stage(app.layout.canvas, w, h, app.ui.last_cell_px);
    let inner = card.inner(Margin::new(1, 1));
    let along = |p: u16, start: u16, len: u16, total: f32| {
        (f32::from(p.saturating_sub(start)) + 0.5) * total / EMU / f32::from(len.max(1))
    };
    [
        along(pos.x, inner.x, inner.width, w),
        along(pos.y, inner.y, inner.height, h),
    ]
}

fn text_ui_mouse(
    app: &mut StudioApp,
    m: MouseEvent,
    hit: Option<StudioHit>,
) -> Result<Option<bool>> {
    use MouseButton::Left;
    use MouseEventKind::{Down, Drag, Up};
    let pt = text_pt(app, Position::new(m.column, m.row));
    let start = match (m.kind, hit) {
        (Down(Left), Some(StudioHit::TextShapeHandle(id, h))) => Some((id, DragKind::Resize(h))),
        (Down(Left), Some(StudioHit::TextShapeRotate(id))) => Some((id, DragKind::Rotate)),
        _ => None,
    };
    if let Some((id, kind)) = start {
        ensure!(!app.read_only, "writes disabled by --read-only");
        select(app, [id]);
        app.ui.selected_shape_id = Some(id);
        app.manip.drag = Some(kind);
        app.manip.anchor_pt = pt;
        app.manip.current_pt = pt;
        return Ok(Some(true));
    }
    match (m.kind, app.manip.drag) {
        (
            Drag(Left) | Up(Left),
            Some(kind @ (DragKind::Move | DragKind::Resize(_) | DragKind::Rotate)),
        ) => {
            drag(app, kind, pt, m.modifiers, m.kind == Up(Left))?;
            Ok(Some(true))
        }
        _ => Ok(None),
    }
}

/// Shift+Arrow resizes and Ctrl+Arrow or Alt+Left/Right rotates the selection.
fn text_ui_key(app: &mut StudioApp, k: KeyEvent) -> Result<Option<bool>> {
    use KeyCode::*;
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let alt = k.modifiers.contains(KeyModifiers::ALT) && matches!(k.code, Left | Right);
    let shift = k.modifiers.contains(KeyModifiers::SHIFT);
    let ids = selection(app);
    if !matches!(k.code, Left | Right | Up | Down) || !(ctrl || alt || shift) || ids.is_empty() {
        return Ok(None);
    }
    let slide_id = app.ui.selected_slide_id;
    let shapes = app.session.deck().shapes(slide_id)?;
    let step = (4. * EMU) as i64;
    let mut edits = vec![];
    for s in shapes.iter().filter(|s| ids.contains(&s.id)) {
        let Some(mut x) = transform(s) else {
            continue;
        };
        if ctrl || alt {
            if s.locks.no_rot {
                continue;
            }
            let turn = if matches!(k.code, Left | Up) { -15 } else { 15 };
            x.rot_60k = (x.rot_60k + turn * 60_000).rem_euclid(21_600_000);
        } else {
            if s.locks.no_resize {
                continue;
            }
            match k.code {
                Right => x.ext_cx += step,
                Left => x.ext_cx = (x.ext_cx - step).max(step),
                Down => x.ext_cy += step,
                _ => x.ext_cy = (x.ext_cy - step).max(step),
            }
        }
        edits.push(PptxEdit::MoveResizeRotateShape {
            slide_id,
            shape_id: s.id,
            xfrm: x,
        });
    }
    ensure!(!edits.is_empty(), "The shape is locked");
    apply(app, &edits, ids)?;
    Ok(Some(true))
}

// ---------------------------------------------------------------- Overlays

fn ruler_cols(view: &StudioFrameView<'_>) -> u16 {
    (20. / f32::from(view.cell_px.0.max(1))).ceil() as u16
}

/// Gridlines, guides, the ink draft, animation badges, rulers and the focus pill.
fn paint_overlays(view: &StudioFrameView<'_>, scene: &SlideScene, slot: &mut chrome::Slot<'_, '_>) {
    let ui = view.ui;
    let vp = view.viewport;
    if ui.show_gridlines {
        let step = match ui.ruler_unit {
            RulerUnit::Inch => 36.,
            RulerUnit::Cm => 72. / 2.54,
        };
        if step * vp.scale_px_per_pt >= 6. {
            let color = [128, 140, 160, 70];
            let [l, t] = local(view, [0., 0.]);
            let [r, b] = local(view, [vp.slide_w_pt, vp.slide_h_pt]);
            for axis in 0..2 {
                let limit = if axis == 0 {
                    vp.slide_w_pt
                } else {
                    vp.slide_h_pt
                };
                let mut v = step;
                while v < limit {
                    let at = local(view, [v, v])[axis].round();
                    let line = if axis == 0 {
                        [at, t, 1., b - t]
                    } else {
                        [l, at, r - l, 1.]
                    };
                    slot.surf.fill_rect(line, color);
                    v += step;
                }
            }
        }
    }
    let new = match view.manip.drag {
        Some(DragKind::NewGuideH) => Some((false, view.manip.current_pt[1])),
        Some(DragKind::NewGuideV) => Some((true, view.manip.current_pt[0])),
        _ => None,
    };
    let shown = ui.show_guides.then_some(());
    let lines = shown
        .into_iter()
        .flat_map(|_| {
            let h = ui.guides_h_pt.iter().map(|y| (false, *y));
            h.chain(ui.guides_v_pt.iter().map(|x| (true, *x)))
        })
        .chain(new);
    let [.., cw_px, ch_px] = vp.canvas_px;
    for (vertical, pos) in lines {
        let at = local(view, [pos, pos])[usize::from(!vertical)].round();
        let len = if vertical { ch_px } else { cw_px };
        let mut s = 0.;
        while s < len {
            let d = (len - s).min(6.);
            let dash = if vertical {
                [at, s, 1., d]
            } else {
                [s, at, d, 1.]
            };
            slot.surf.fill_rect(dash, [232, 120, 40, 230]);
            s += 10.;
        }
    }
    paint_ink_draft(view, slot.surf);
    paint_badges(view, scene, slot);
    if ui.show_rulers && ui.view_mode == ViewMode::Normal {
        paint_rulers(view, scene, slot);
    }
    if ui.show_guides {
        guide_hits(view, slot.hits);
    }
    if ui.view_mode == ViewMode::Focus {
        let area = view.layout.canvas;
        let label = if ui.ko {
            "집중 모드 종료 (Esc)"
        } else {
            "Exit focus (Esc)"
        };
        let width: u16 = label
            .chars()
            .map(|c| if c.is_ascii() { 1 } else { 2 })
            .sum();
        let w = (width + 4).min(area.width);
        let pill = Rect::new(area.right() - w, area.y, w, area.height.min(1));
        slot.tile(view, pill, |bar| {
            bar.button(pill, StudioHit::FocusExit, label, false);
        });
    }
}

/// Guide grips on the desk margins and ruler cells, clear of the slide.
fn guide_hits(view: &StudioFrameView<'_>, hits: &mut HitMap<StudioHit>) {
    let area = view.layout.canvas;
    let vp = view.viewport;
    let (cw, ch) = (
        f32::from(view.cell_px.0.max(1)),
        f32::from(view.cell_px.1.max(1)),
    );
    let [sx, sy, sw, sh] = vp.slide_rect_px;
    let (c0, c1) = ((sx / cw).floor() as u16, ((sx + sw) / cw).ceil() as u16);
    let (r0, r1) = ((sy / ch).floor() as u16, ((sy + sh) / ch).ceil() as u16);
    let rulers = view.ui.show_rulers && view.ui.view_mode == ViewMode::Normal;
    let (rw, rh) = if rulers {
        (ruler_cols(view), 1)
    } else {
        (0, 0)
    };
    for (i, y) in view.ui.guides_h_pt.iter().enumerate() {
        let row = (vp.pt_to_px([0., *y])[1] / ch) as u16;
        let left = Rect::new(area.x, row, c0.saturating_sub(area.x).max(rw), 1);
        let right = Rect::new(c1, row, area.right().saturating_sub(c1), 1);
        for r in [left, right] {
            hits.push(r.intersection(area), StudioHit::GuideLineH(i));
        }
    }
    for (i, x) in view.ui.guides_v_pt.iter().enumerate() {
        let col = (vp.pt_to_px([*x, 0.])[0] / cw) as u16;
        let top = Rect::new(col, area.y, 1, r0.saturating_sub(area.y).max(rh));
        let bottom = Rect::new(col, r1, 1, area.bottom().saturating_sub(r1));
        for r in [top, bottom] {
            hits.push(r.intersection(area), StudioHit::GuideLineV(i));
        }
    }
}

fn paint_ink_draft(view: &StudioFrameView<'_>, surf: &mut PixelSurface<'_>) {
    let points = &view.ui.draw_draft_pt;
    let tool = view.ui.draw_tool;
    if view.manip.drag != Some(DragKind::DrawInk) || tool == DrawTool::Eraser || points.is_empty() {
        return;
    }
    let high = tool == DrawTool::Highlighter;
    let [r, g, b] = view.ui.draw_color;
    let color = [r, g, b, if high { 110 } else { 255 }];
    let width_pt = if high {
        12.
    } else {
        view.ui.draw_width_pt.max(1.5)
    };
    let mut path = PathBuilder::new();
    let [x, y] = local(view, points[0]);
    path.move_to(x, y);
    path.line_to(x + 0.01, y);
    for p in &points[1..] {
        let [x, y] = local(view, *p);
        path.line_to(x, y);
    }
    if let Some(path) = path.finish() {
        surf.stroke_path(&path, width_pt * view.viewport.scale_px_per_pt, color);
    }
}

/// Sequence numbers at each animated shape's top-left corner.
fn paint_badges(view: &StudioFrameView<'_>, scene: &SlideScene, slot: &mut chrome::Slot<'_, '_>) {
    let drawer = view
        .right_drawer
        .is_some_and(|d| d.kind == DrawerKind::Animations);
    if !(drawer || view.ui.active_tab == RibbonTabId::Animations) {
        return;
    }
    let mut anims: Vec<_> = view
        .active_animations
        .iter()
        .filter(|a| a.target_shape_id != 0)
        .collect();
    anims.sort_by_key(|a| a.order);
    let mut labels = std::collections::BTreeMap::<u32, Vec<String>>::new();
    for (n, a) in anims.iter().enumerate() {
        labels
            .entry(a.target_shape_id)
            .or_default()
            .push((n + 1).to_string());
    }
    let area = view.layout.canvas;
    let (cw, ch) = (
        f32::from(view.cell_px.0.max(1)),
        f32::from(view.cell_px.1.max(1)),
    );
    for (id, numbers) in labels {
        let Some(b) = scene.hit_bounds.iter().find(|b| b.shape_id == id) else {
            continue;
        };
        let [_, _, w, h] = b.local_rect_pt;
        let corner = Frame {
            tx: matrix(b.transform),
            w,
            h,
        }
        .bounds()
        .lo;
        let [x, y] = view.viewport.pt_to_px(corner);
        let text = numbers.join(",");
        let r = Rect::new((x / cw) as u16, (y / ch) as u16, text.len() as u16 + 2, 1);
        let r = r.intersection(area);
        if r.is_empty() {
            continue;
        }
        slot.tile(view, r, |bar| {
            let rect = bar.px(r);
            bar.ctx
                .surf
                .fill_rounded_rect(rect, 4., view.palette.accent);
            bar.center(r, &text, [255; 4], UiFontRole::ScaleBadge);
        });
    }
}

/// The top and left rulers in the chosen unit, shading the selection's extent.
fn paint_rulers(view: &StudioFrameView<'_>, scene: &SlideScene, slot: &mut chrome::Slot<'_, '_>) {
    let area = view.layout.canvas;
    let vp = view.viewport;
    let p = view.palette;
    let (cw, ch) = (
        f32::from(view.cell_px.0.max(1)),
        f32::from(view.cell_px.1.max(1)),
    );
    let unit = match view.ui.ruler_unit {
        RulerUnit::Inch => 72.,
        RulerUnit::Cm => 72. / 2.54,
    };
    let ppu = unit * vp.scale_px_per_pt;
    let subdivisions: &[i32] = match view.ui.ruler_unit {
        RulerUnit::Inch => &[8, 4, 2, 1],
        RulerUnit::Cm => &[10, 2, 1],
    };
    let sub = subdivisions
        .iter()
        .copied()
        .find(|n| ppu / *n as f32 >= 5.)
        .unwrap_or(1);
    let ids = if view.manip.selected_ids.is_empty() {
        view.ui.selected_shape_id.into_iter().collect()
    } else {
        view.manip.selected_ids.clone()
    };
    let extent = scene
        .hit_bounds
        .iter()
        .filter(|b| ids.contains(&b.shape_id))
        .map(|b| {
            let [_, _, w, h] = b.local_rect_pt;
            Frame {
                tx: matrix(b.transform),
                w,
                h,
            }
            .bounds()
        })
        .reduce(Bounds::union);
    let top = Rect {
        height: area.height.min(1),
        ..area
    };
    let left = Rect::new(
        area.x,
        area.y + 1,
        ruler_cols(view).min(area.width),
        area.height.saturating_sub(1),
    );
    for (vertical, r) in [(false, top), (true, left)] {
        if r.is_empty() || ppu < 4. {
            continue;
        }
        let axis = usize::from(vertical);
        slot.tile(view, r, |bar| {
            let origin = [f32::from(r.x) * cw, f32::from(r.y) * ch];
            let at = |v: f32| vp.pt_to_px([v, v])[axis] - origin[axis];
            let [_, _, rw, rh] = bar.px(r);
            let (len, thick) = if vertical {
                (rh, rw.min(20.))
            } else {
                (rw, rh.min(16.))
            };
            // a..b along the ruler, s..e across it.
            let rect = |a: f32, b: f32, s: f32, e: f32| {
                if vertical {
                    [s, a, e - s, b - a]
                } else {
                    [a, s, b - a, e - s]
                }
            };
            bar.ctx
                .surf
                .fill_rect(rect(0., len, 0., thick), p.chrome_bar);
            let limit = if vertical {
                vp.slide_h_pt
            } else {
                vp.slide_w_pt
            };
            let (a, b) = (at(0.).max(0.), at(limit).min(len));
            if b > a {
                bar.ctx
                    .surf
                    .fill_rect(rect(a, b, 0., thick - 1.), p.surface_elevated);
            }
            if let Some(e) = extent {
                let (lo, hi) = (at(e.lo[axis]).max(0.), at(e.hi[axis]).min(len));
                if hi > lo {
                    bar.ctx
                        .surf
                        .fill_rect(rect(lo, hi, 0., thick - 1.), p.accent_soft);
                }
            }
            bar.ctx
                .surf
                .fill_rect(rect(0., len, thick - 1., thick), p.border);
            let px = bar.size(UiFontRole::ScaleBadge).min(10.);
            let mut last = f32::NEG_INFINITY;
            let count = (limit / unit * sub as f32).floor() as i32;
            for i in 0..=count {
                let pos = at(i as f32 * unit / sub as f32).round();
                if !(0.0..len).contains(&pos) {
                    continue;
                }
                let major = i % sub == 0;
                let tick: f32 = match (major, sub % 2 == 0 && i % (sub / 2).max(1) == 0) {
                    (true, _) => 8.,
                    (false, true) => 5.,
                    _ => 3.,
                };
                let tick = tick.min(thick - 2.);
                bar.ctx
                    .surf
                    .fill_rect(rect(pos, pos + 1., thick - 1. - tick, thick - 1.), p.muted);
                if !major || i == 0 {
                    continue;
                }
                // Labels skip a tick rather than overlap their neighbor.
                let label = (i / sub).to_string();
                let width = bar.measure(&label, px);
                let start = pos + 2.;
                let end = start + if vertical { px } else { width };
                if start > last + 3. && end < len && (!vertical || width <= thick - 3.) {
                    let place = if vertical {
                        [2., start - 1., thick - 3., px + 2.]
                    } else {
                        [start, 0., width + 2., px + 2.]
                    };
                    bar.text(&label, place, px, p.ink_soft);
                    last = end;
                }
            }
        });
    }
    slot.hits.push(top, StudioHit::RulerH);
    slot.hits.push(left, StudioHit::RulerV);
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

    #[test]
    fn text_draft_belongs_to_one_document_revision() -> Result<()> {
        let mut app = workspace()?;
        let slide = app.ui.selected_slide_id;
        app.perform_action(ActionId::InsertRect);
        let draft = Working {
            owner: doc_key(&app),
            body: TextBody::default(),
            guide: None,
            typing: None,
            undo: vec![],
            redo: vec![],
        };
        let bytes = app.session.deck().package().source_bytes().as_ptr();
        draft.check_owner(&app)?;
        app.deck_epoch += 1;
        assert!(draft.check_owner(&app).is_err());
        let (epoch, shape) = (
            app.deck_epoch - 1,
            app.session.deck().shapes(slide)?.remove(0),
        );
        let mut xfrm = transform(&shape).unwrap();
        xfrm.off_x += 12700;
        let edit = PptxEdit::MoveResizeRotateShape {
            slide_id: slide,
            shape_id: shape.id,
            xfrm,
        };
        app.apply_deck_edits(&[edit], None)?;
        app.deck_epoch = epoch;
        assert_eq!(app.session.deck().package().source_bytes().as_ptr(), bytes);
        assert!(draft.check_owner(&app).is_err());
        WORKING.set(Some(draft));
        snapshot(&app, slide)?;
        clear_working();
        assert!(WORKING.with_borrow(Option::is_none) && SNAPSHOT.with_borrow(Option::is_none));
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
        press(&mut app, Enter, KeyModifiers::CONTROL)?;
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
        apply_text_format(&mut app, TextFormatPatch::Color(Some([12, 34, 56])))?;
        begin_text(&mut app, id, None)?;
        let before = app.inline_target.as_ref().unwrap().original.clone();
        assert_eq!(app.draft, "Hello");
        // An empty caret only styles what is typed next; select the text first.
        press(&mut app, Char('a'), KeyModifiers::CONTROL)?;
        apply_text_format(&mut app, TextFormatPatch::Italic(true))?;
        assert_eq!(app.inline_target.as_ref().unwrap().original, before);
        press(&mut app, Enter, KeyModifiers::CONTROL)?;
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
        crate::studio::popovers::table_grid_insert(&mut app, 3, 3)?;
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
        finish_text(&mut app, false)?;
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
