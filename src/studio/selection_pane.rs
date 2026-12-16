//! The Selection pane, the slide sorter and slide master views, and slide
//! sections.
use super::{
    canvas_edit,
    chrome::{columns, rows, trailing, Chrome},
    dialogs::{parse_hex, DialogField, DialogKind, DialogState},
    filmstrip::{master_parts, paint_chevron, ThumbnailCache},
    geom::DirtySlots,
    input::InputOutcome,
    ActionId, DragKind, SlideViewport, StudioApp, StudioFrameView, StudioHit, ViewMode,
};
use crate::render::{
    raster::studio_media_key, render_scene_to_surface, scene::hidden_shape_ids, MediaCache,
};
use anyhow::{bail, ensure, Context, Result};
use bitefoundry_pixel_ui::{
    DrawCtx, PixelSurface,
    UiFontRole::{Primary, ScaleBadge, Secondary},
};
use bitefoundry_pptx::{
    ColorSpec, FillSpec, PlaceholderRef, PptxDeck, PptxEdit, SectionInfo, ShapeGeom, ShapeKind,
    ShapeLock, ShapeNode, TextBody, TextParagraph,
};
use bitefoundry_tui_mouse::HitMap;
use ratatui::{
    crossterm::event::{
        Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    },
    layout::{Margin, Position, Rect},
    style::Modifier,
    widgets::Paragraph,
    Frame,
};
use std::{
    borrow::Cow,
    cell::Cell,
    collections::BTreeSet,
    time::{Duration, Instant},
};
use tiny_skia::{FilterQuality, Transform};

thread_local! {
    /// The last sorter press, for double clicks.
    static SORTER_CLICK: Cell<Option<(u32, Instant)>> = const { Cell::new(None) };
}

const EMU: f32 = 12700.;

// ---------------------------------------------------------------- Selection pane

/// A Selection pane row, front to back.
struct Row {
    id: u32,
    name: String,
    depth: u16,
    /// Some(expanded) for groups.
    group: Option<bool>,
    locked: bool,
    hidden: bool,
}

impl Row {
    /// Only top-level rows carry the eye, lock, rename and order buttons.
    fn top(&self) -> bool {
        self.depth == 0
    }
}

fn pane_rows(shapes: &[ShapeNode], expanded: &BTreeSet<u32>, hidden: &BTreeSet<u32>) -> Vec<Row> {
    fn walk(
        out: &mut Vec<Row>,
        shapes: &[ShapeNode],
        depth: u16,
        expanded: &BTreeSet<u32>,
        hidden: &BTreeSet<u32>,
    ) {
        for s in shapes.iter().rev() {
            let children = match &s.kind {
                ShapeKind::Group { children, .. } => Some(children),
                _ => None,
            };
            let open = children.is_some() && expanded.contains(&s.id);
            out.push(Row {
                id: s.id,
                name: if s.name.trim().is_empty() {
                    format!("Shape {}", s.id)
                } else {
                    s.name.clone()
                },
                depth,
                group: children.map(|_| open),
                locked: s.locks.no_move,
                hidden: hidden.contains(&s.id),
            });
            if let (Some(children), true) = (children, open) {
                walk(out, children, depth + 1, expanded, hidden);
            }
        }
    }
    let mut out = vec![];
    walk(&mut out, shapes, 0, expanded, hidden);
    out
}

fn slide_part(deck: &PptxDeck, slide_id: u32) -> Option<String> {
    let slide = deck.slides().iter().find(|s| s.slide_id == slide_id)?;
    Some(slide.part_path.clone())
}

fn view_rows(view: &StudioFrameView<'_>) -> Vec<Row> {
    let master = view.ui.view_mode == ViewMode::SlideMaster;
    let shapes: Cow<'_, [ShapeNode]> = if master {
        Cow::Borrowed(view.master_shapes.unwrap_or_default())
    } else {
        canvas_edit::view_shapes(view, view.ui.selected_slide_id)
    };
    let part = if master {
        view.ui.master_part.clone()
    } else {
        slide_part(view.deck, view.ui.selected_slide_id)
    };
    let hidden: Cow<'_, BTreeSet<u32>> = match view.master_scene {
        Some(scene) if master => Cow::Borrowed(&scene.hidden_shapes),
        _ if !master && view.active_shapes.is_some() => Cow::Borrowed(view.active_hidden_shapes),
        _ => Cow::Owned(part.map_or_else(BTreeSet::new, |p| hidden_shape_ids(view.deck, &p))),
    };
    pane_rows(&shapes, &view.ui.selection_expanded, &hidden)
}

/// The part the pane edits and its shapes: the open master part, else the slide.
fn target(app: &mut StudioApp) -> Result<(String, Vec<ShapeNode>)> {
    if app.ui.view_mode == ViewMode::SlideMaster {
        let part = app
            .ui
            .master_part
            .clone()
            .context("No master part is open")?;
        app.prepare_master_part(false);
        let shapes = app.master_shapes_cache.as_ref().map(|c| c.2.clone());
        return Ok((part, shapes.unwrap_or_default()));
    }
    let id = app.ui.selected_slide_id;
    let deck = app.session.deck();
    Ok((slide_part(deck, id).context("No slide")?, deck.shapes(id)?))
}

fn app_rows(app: &mut StudioApp) -> Result<(String, Vec<ShapeNode>, Vec<Row>)> {
    let (part, shapes) = target(app)?;
    let hidden = hidden_shape_ids(app.session.deck(), &part);
    let rows = pane_rows(&shapes, &app.ui.selection_expanded, &hidden);
    Ok((part, shapes, rows))
}

fn pane_area(view: &StudioFrameView<'_>) -> Rect {
    view.layout
        .right_drawer_overlay
        .unwrap_or(view.layout.right_drawer)
}

/// Row icons drawn with primitives so they need no symbol font.
#[derive(Clone, Copy)]
enum Icon {
    Eye(bool),
    Lock(bool),
    Up,
    Down,
    Rename,
}

fn paint_icon(
    surf: &mut PixelSurface<'_>,
    [x, y, w, h]: [f32; 4],
    icon: Icon,
    color: [u8; 4],
    bg: [u8; 4],
) {
    let (cx, cy) = ((x + w / 2.).round(), (y + h / 2.).round());
    match icon {
        Icon::Eye(open) => {
            surf.fill_circle(cx, cy, 4.5, color);
            surf.fill_circle(cx, cy, 3., bg);
            if open {
                surf.fill_circle(cx, cy, 1.6, color);
            } else {
                surf.draw_line([cx - 6., cy + 5.], [cx + 6., cy - 5.], 1.5, color);
            }
        }
        Icon::Lock(locked) => {
            surf.fill_rect([cx - 4., cy - 1., 8., 6.], color);
            let lift = if locked { 0. } else { 3. };
            surf.stroke_rounded_rect([cx - 3., cy - 6. - lift, 6., 7.], 3., 1.5, color);
        }
        Icon::Up | Icon::Down => {
            let s = if matches!(icon, Icon::Up) { 1. } else { -1. };
            surf.draw_line([cx - 4., cy + 2. * s], [cx, cy - 2. * s], 1.5, color);
            surf.draw_line([cx, cy - 2. * s], [cx + 4., cy + 2. * s], 1.5, color);
        }
        Icon::Rename => {
            surf.draw_line([cx - 4., cy + 4.], [cx + 4., cy - 4.], 2., color);
            surf.fill_rect([cx - 5., cy + 4., 3., 1.], color);
        }
    }
}

fn buttons(row: &Row) -> [(StudioHit, Icon); 5] {
    [
        (StudioHit::SelectionEye(row.id), Icon::Eye(!row.hidden)),
        (StudioHit::SelectionLock(row.id), Icon::Lock(row.locked)),
        (StudioHit::SelectionMoveDown(row.id), Icon::Down),
        (StudioHit::SelectionMoveUp(row.id), Icon::Up),
        (StudioHit::SelectionRename(row.id), Icon::Rename),
    ]
}

/// The buttons that fit a row of this width.
fn button_count(width: u16) -> usize {
    match width {
        0..=13 => 0,
        14..=23 => 2,
        _ => 5,
    }
}

pub fn paint_drawer(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    let p = view.palette;
    ctx.surf.clear(p.chrome_drawer);
    let area = pane_area(view);
    if area.width < 6 || area.height < 3 {
        return;
    }
    let all = view_rows(view);
    let mut bar = Chrome::new(view, area, ctx, hits);
    let mut body = area.inner(Margin::new(1, 0));
    let mut header = rows(&mut body, 2);
    header.height = 1;
    let title = if view.ui.ko { "선택" } else { "Selection" };
    let count = all.len().to_string();
    let w = bar.width(&count, Secondary) + 1;
    bar.label(trailing(&mut header, w), &count, p.muted, Secondary);
    bar.label(header, title, p.ink, Primary);
    if all.is_empty() {
        let empty = if view.ui.ko {
            "도형 없음"
        } else {
            "No shapes"
        };
        bar.label(rows(&mut body, 1), empty, p.muted, Secondary);
        return;
    }
    let start = view.ui.selection_scroll.min(all.len() - 1);
    for (i, row) in all.iter().enumerate().skip(start) {
        if body.is_empty() {
            break;
        }
        let r = rows(&mut body, 1);
        let hit = StudioHit::SelectionRow(i);
        bar.register(r, hit);
        let chosen =
            view.manip.selected_ids.contains(&row.id) || view.ui.selected_shape_id == Some(row.id);
        let bg = if chosen {
            p.accent_soft
        } else if bar.hover == Some(hit) {
            p.btn_hover
        } else {
            p.chrome_drawer
        };
        let px = bar.px(r);
        bar.ctx.surf.fill_rect(px, bg);
        if view.ui.selection_selected == i {
            bar.ctx.surf.fill_rect([px[0], px[1], 2., px[3]], p.accent);
        }
        let mut rest = r;
        if row.top() {
            for (hit, icon) in buttons(row).into_iter().take(button_count(r.width)) {
                let b = trailing(&mut rest, 2);
                bar.register(b, hit);
                let fill = if bar.hover == Some(hit) {
                    p.btn_hover
                } else {
                    bg
                };
                let bpx = bar.px(b);
                bar.ctx.surf.fill_rect(bpx, fill);
                let ink = match icon {
                    Icon::Eye(false) | Icon::Lock(false) => p.muted,
                    _ => p.ink_soft,
                };
                paint_icon(bar.ctx.surf, bpx, icon, ink, fill);
            }
        }
        let indent = (row.depth * 2).min(rest.width);
        rest.x += indent;
        rest.width -= indent;
        if let Some(open) = row.group {
            let chevron = Rect {
                width: 2.min(rest.width),
                ..rest
            };
            paint_chevron(bar.ctx.surf, bar.px(chevron), open, p.ink_soft);
        }
        let skip = 2.min(rest.width);
        rest.x += skip;
        rest.width -= skip;
        let ink = if row.hidden { p.muted } else { p.ink };
        bar.label(rest, &row.name, ink, Secondary);
    }
}

/// The text view of the Selection pane.
pub fn render_text(
    frame: &mut Frame<'_>,
    area: Rect,
    view: &StudioFrameView<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    if area.is_empty() {
        return;
    }
    let all = view_rows(view);
    let mut body = area;
    let title = if view.ui.ko { "선택" } else { "Selection" };
    frame.render_widget(
        Paragraph::new(format!("{title} ({})", all.len())).style(view.styles.secondary_style()),
        rows(&mut body, 1),
    );
    for (i, row) in all.iter().enumerate().skip(view.ui.selection_scroll) {
        if body.is_empty() {
            break;
        }
        let r = rows(&mut body, 1);
        hits.push(r, StudioHit::SelectionRow(i));
        let chosen =
            view.manip.selected_ids.contains(&row.id) || view.ui.selected_shape_id == Some(row.id);
        let mut style = if chosen {
            view.styles.brand_pill_style(false)
        } else {
            view.styles.primary_style()
        };
        if view.ui.selection_selected == i {
            style = style.add_modifier(Modifier::REVERSED);
        }
        let mut rest = r;
        if row.top() {
            for (hit, icon) in buttons(row).into_iter().take(button_count(r.width)) {
                let glyph = match icon {
                    Icon::Eye(true) => "●",
                    Icon::Eye(false) => "○",
                    Icon::Lock(true) => "■",
                    Icon::Lock(false) => "□",
                    Icon::Up => "▲",
                    Icon::Down => "▼",
                    Icon::Rename => "✎",
                };
                let b = trailing(&mut rest, 2);
                hits.push(b, hit);
                frame.render_widget(Paragraph::new(glyph).style(style), b);
            }
        }
        let chevron = match row.group {
            Some(true) => "▾ ",
            Some(false) => "▸ ",
            None => "  ",
        };
        let indent = "  ".repeat(usize::from(row.depth));
        frame.render_widget(
            Paragraph::new(format!("{indent}{chevron}{}", row.name)).style(style),
            rest,
        );
    }
}

/// A press on a group row's chevron expands or collapses it.
pub(super) fn chevron_click(app: &mut StudioApp, m: MouseEvent) -> bool {
    if m.kind != MouseEventKind::Down(MouseButton::Left) {
        return false;
    }
    let Some(StudioHit::SelectionRow(i)) = app.hits.hit(m.column, m.row) else {
        return false;
    };
    let Some(rect) = app.hits.find_rect(|h| *h == StudioHit::SelectionRow(i)) else {
        return false;
    };
    let Ok((_, _, all)) = app_rows(app) else {
        return false;
    };
    let Some(row) = all.get(i).filter(|r| r.group.is_some()) else {
        return false;
    };
    let x = rect.x + row.depth * 2;
    if !(x..x + 2).contains(&m.column) {
        return false;
    }
    if !app.ui.selection_expanded.remove(&row.id) {
        app.ui.selection_expanded.insert(row.id);
    }
    app.ui.selection_selected = i;
    app.drawer_focus = true;
    true
}

fn focus_row(app: &mut StudioApp, all: &[Row], i: usize) {
    let Some(row) = all.get(i) else {
        return;
    };
    app.ui.selection_selected = i;
    canvas_edit::select(app, [row.id]);
    // Keep the row inside the list below the two header rows.
    let area = app
        .layout
        .right_drawer_overlay
        .unwrap_or(app.layout.right_drawer);
    let visible = usize::from(area.height.saturating_sub(2)).max(1);
    if i < app.ui.selection_scroll {
        app.ui.selection_scroll = i;
    } else if i >= app.ui.selection_scroll + visible {
        app.ui.selection_scroll = i + 1 - visible;
    }
}

fn toggle_eye(app: &mut StudioApp, part: &str, id: u32, hidden: bool) -> Result<()> {
    let value = if hidden { None } else { Some("1") };
    app.patch_shape_attrs(part, id, &[("hidden", value)], "Toggle visibility")?;
    Ok(())
}

fn toggle_lock(app: &mut StudioApp, shapes: &[ShapeNode], id: u32) -> Result<()> {
    ensure!(
        app.ui.view_mode != ViewMode::SlideMaster,
        "Locks apply to slide shapes"
    );
    let s = shapes
        .iter()
        .find(|s| s.id == id)
        .context("Shape not found")?;
    let lock = !s.locks.no_move;
    let edit = PptxEdit::SetShapeLock {
        slide_id: app.ui.selected_slide_id,
        shape_id: id,
        lock: ShapeLock {
            no_move: lock,
            no_resize: lock,
            no_rot: lock,
            ..s.locks
        },
    };
    let ids = canvas_edit::selection(app);
    canvas_edit::apply(app, &[edit], ids)
}

/// Bring one step forward (up) or send one step backward.
fn move_z(app: &mut StudioApp, shapes: &[ShapeNode], id: u32, up: bool) -> Result<()> {
    ensure!(
        app.ui.view_mode != ViewMode::SlideMaster,
        "Reordering applies to slide shapes"
    );
    let idx = shapes
        .iter()
        .position(|s| s.id == id)
        .context("Shape not found")?;
    let index = match up {
        true if idx + 1 < shapes.len() => idx + 1,
        false if idx > 0 => idx - 1,
        _ => return Ok(()),
    };
    let edit = PptxEdit::ReorderShapeZ {
        slide_id: app.ui.selected_slide_id,
        shape_id: id,
        index,
    };
    canvas_edit::apply(app, &[edit], BTreeSet::from([id]))?;
    let (_, _, all) = app_rows(app)?;
    if let Some(i) = all.iter().position(|r| r.id == id) {
        focus_row(app, &all, i);
    }
    Ok(())
}

fn open_rename(app: &mut StudioApp, part: String, row: &Row) {
    let ko = app.ui.ko;
    let mut state = DialogState::new(
        DialogKind::ShapeRename,
        ko,
        if ko {
            "도형 이름 바꾸기"
        } else {
            "Rename shape"
        },
        vec![
            DialogField::text("name", if ko { "이름" } else { "Name" }, row.name.as_str())
                .required(),
        ],
    );
    state.target_id = Some(row.id);
    state.payload_tag = part;
    app.open_dialog(state);
}

/// Keys while the Selection pane has focus.
pub fn handle_key(app: &mut StudioApp, key: KeyEvent) -> InputOutcome {
    match pane_key(app, key) {
        Ok(false) => InputOutcome::Ignored,
        Ok(true) => InputOutcome::Base,
        Err(e) => {
            app.toasts.error(e.to_string());
            InputOutcome::Base
        }
    }
}

fn pane_key(app: &mut StudioApp, key: KeyEvent) -> Result<bool> {
    use KeyCode::*;
    if key.code == Esc {
        app.drawer_focus = false;
        return Ok(true);
    }
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let (part, shapes, all) = app_rows(app)?;
    let Some(last) = all.len().checked_sub(1) else {
        return Ok(false);
    };
    let cur = app.ui.selection_selected.min(last);
    let row = &all[cur];
    match key.code {
        Up if alt => move_z(app, &shapes, row.id, true)?,
        Down if alt => move_z(app, &shapes, row.id, false)?,
        Char(']') if row.top() => move_z(app, &shapes, row.id, true)?,
        Char('[') if row.top() => move_z(app, &shapes, row.id, false)?,
        Up => focus_row(app, &all, cur.saturating_sub(1)),
        Down => focus_row(app, &all, (cur + 1).min(last)),
        Home => focus_row(app, &all, 0),
        End => focus_row(app, &all, last),
        Right | Left if row.group.is_some() => {
            if key.code == Right {
                app.ui.selection_expanded.insert(row.id);
            } else {
                app.ui.selection_expanded.remove(&row.id);
            }
        }
        Enter | F(2) if row.top() => open_rename(app, part, row),
        Char('h' | 'H') if row.top() => toggle_eye(app, &part, row.id, row.hidden)?,
        Char('l' | 'L') if row.top() => toggle_lock(app, &shapes, row.id)?,
        _ => return Ok(false),
    }
    Ok(true)
}

/// Selection*, Sorter*, Section* and MasterPart hits.
pub fn handle_hit(app: &mut StudioApp, hit: StudioHit) -> InputOutcome {
    if let Err(e) = hit_inner(app, hit) {
        app.toasts.error(e.to_string());
    }
    InputOutcome::Base
}

fn hit_inner(app: &mut StudioApp, hit: StudioHit) -> Result<()> {
    use StudioHit::*;
    match hit {
        SelectionRow(i) => {
            let (_, _, all) = app_rows(app)?;
            focus_row(app, &all, i);
            app.drawer_focus = true;
        }
        SelectionEye(id) => {
            let (part, _, all) = app_rows(app)?;
            let hidden = all.iter().any(|r| r.id == id && r.hidden);
            toggle_eye(app, &part, id, hidden)?;
        }
        SelectionLock(id) => {
            let (_, shapes, _) = app_rows(app)?;
            toggle_lock(app, &shapes, id)?;
        }
        SelectionRename(id) => {
            let (part, _, all) = app_rows(app)?;
            let row = all.iter().find(|r| r.id == id).context("Shape not found")?;
            open_rename(app, part, row);
        }
        SelectionMoveUp(id) | SelectionMoveDown(id) => {
            let (_, shapes, _) = app_rows(app)?;
            move_z(app, &shapes, id, matches!(hit, SelectionMoveUp(_)))?;
        }
        SorterSlide(id) => click_slide(app, id, false, false),
        SorterSection(i) | SectionHeader(i) => select_section(app, i),
        SectionToggle(i) => {
            let id = app.session.deck().sections().get(i).map(|s| s.id.clone());
            toggle_collapse(app, id.context("Section not found")?);
        }
        MasterPart(i) => open_master_part(app, i),
        _ => {}
    }
    Ok(())
}

// ---------------------------------------------------------------- Sections

fn select_section(app: &mut StudioApp, i: usize) {
    let deck = app.session.deck();
    let Some(section) = deck.sections().get(i) else {
        return;
    };
    let ids: BTreeSet<u32> = section.slide_ids.iter().copied().collect();
    let first = deck.slides().iter().find(|s| ids.contains(&s.slide_id));
    if let Some(first) = first.map(|s| s.slide_id) {
        app.select_slide(first);
    }
    app.ui.selected_slide_ids = ids;
}

fn toggle_collapse(app: &mut StudioApp, id: String) {
    if !app.ui.collapsed_sections.remove(&id) {
        app.ui.collapsed_sections.insert(id);
    }
}

/// The section holding the active slide.
fn current_section(app: &StudioApp) -> Result<SectionInfo> {
    let slide = app.ui.selected_slide_id;
    let sections = app.session.deck().sections();
    let found = sections.iter().find(|s| s.slide_ids.contains(&slide));
    found.cloned().context(if app.ui.ko {
        "이 슬라이드는 구역에 속하지 않습니다"
    } else {
        "This slide is not in a section"
    })
}

/// A braced GUID no existing section uses.
fn new_section_id(taken: &[SectionInfo]) -> String {
    use std::hash::{BuildHasher, Hasher};
    let state = std::collections::hash_map::RandomState::new();
    let word = |salt: u64| {
        let mut h = state.build_hasher();
        h.write_u64(salt);
        h.finish()
    };
    (0u64..)
        .map(|n| {
            let (a, b) = (word(2 * n), word(2 * n + 1));
            format!(
                "{{{:08X}-{:04X}-{:04X}-{:04X}-{:012X}}}",
                a >> 32,
                (a >> 16) & 0xFFFF,
                a & 0xFFFF,
                b >> 48,
                b & 0xFFFF_FFFF_FFFF
            )
        })
        .find(|id| taken.iter().all(|s| &s.id != id))
        .unwrap_or_default()
}

/// A new section from the selected slides, or from the active slide to the
/// end of its section. Sections stay disjoint and in slide order.
fn add_section(app: &mut StudioApp, name: &str) -> Result<()> {
    ensure!(!name.is_empty(), "Enter a section name");
    let ko = app.ui.ko;
    let deck = app.session.deck();
    let order: Vec<u32> = deck.slides().iter().map(|s| s.slide_id).collect();
    let pos = |id: &u32| order.iter().position(|o| o == id);
    let old = deck.sections().to_vec();
    let current = app.ui.selected_slide_id;
    let take: Vec<u32> = if app.ui.selected_slide_ids.len() > 1 {
        order
            .iter()
            .copied()
            .filter(|id| app.ui.selected_slide_ids.contains(id))
            .collect()
    } else {
        let start = pos(&current).unwrap_or(0);
        let end = old
            .iter()
            .find(|s| s.slide_ids.contains(&current))
            .and_then(|s| s.slide_ids.iter().filter_map(pos).max())
            .unwrap_or(order.len().saturating_sub(1));
        order.get(start..=end).unwrap_or_default().to_vec()
    };
    ensure!(!take.is_empty(), "Select a slide");
    let taken: BTreeSet<u32> = take.iter().copied().collect();
    let mut sections = old.clone();
    for s in &mut sections {
        s.slide_ids.retain(|id| !taken.contains(id));
    }
    let loose: Vec<u32> = order
        .iter()
        .copied()
        .filter(|id| !taken.contains(id) && !sections.iter().any(|s| s.slide_ids.contains(id)))
        .collect();
    let fresh = |sections: &mut Vec<SectionInfo>, name: &str, slide_ids: Vec<u32>| {
        let all: Vec<SectionInfo> = old.iter().chain(sections.iter()).cloned().collect();
        sections.push(SectionInfo {
            id: new_section_id(&all),
            name: name.into(),
            slide_ids,
        });
    };
    if !loose.is_empty() {
        let default = if ko {
            "기본 구역"
        } else {
            "Default Section"
        };
        fresh(&mut sections, default, loose);
    }
    fresh(&mut sections, name, take);
    sections.retain(|s| !s.slide_ids.is_empty());
    sections.sort_by_key(|s| s.slide_ids.iter().filter_map(pos).min());
    let mut edits: Vec<PptxEdit> = old
        .iter()
        .map(|s| PptxEdit::DeleteSection { id: s.id.clone() })
        .collect();
    edits.extend(sections.into_iter().map(PptxEdit::UpsertSection));
    app.apply_labeled_edits(&edits, Some("Add section"), None)?;
    app.ui.selected_slide_ids.clear();
    Ok(())
}

/// Delete the active slide's section; its slides join the previous one, or the next.
fn delete_section(app: &mut StudioApp) -> Result<()> {
    let section = current_section(app)?;
    let sections = app.session.deck().sections().to_vec();
    let i = sections
        .iter()
        .position(|s| s.id == section.id)
        .unwrap_or(0);
    let mut edits = vec![PptxEdit::DeleteSection {
        id: section.id.clone(),
    }];
    let neighbor = if i > 0 {
        Some(i - 1)
    } else {
        sections.get(1).map(|_| 1)
    };
    if let Some(n) = neighbor {
        let mut merged = sections[n].clone();
        if n < i {
            merged.slide_ids.extend(&section.slide_ids);
        } else {
            let mut ids = section.slide_ids.clone();
            ids.extend(merged.slide_ids);
            merged.slide_ids = ids;
        }
        edits.push(PptxEdit::UpsertSection(merged));
    }
    app.apply_labeled_edits(&edits, Some("Delete section"), None)?;
    app.ui.collapsed_sections.remove(&section.id);
    Ok(())
}

// ---------------------------------------------------------------- Commands

fn part_name(deck: &PptxDeck, part: &str) -> String {
    let layout = deck.layouts().iter().find(|l| l.part_path == part);
    let master = deck.masters().iter().find(|m| m.part_path == part);
    layout
        .and_then(|l| l.name.clone().or_else(|| l.kind.clone()))
        .or_else(|| master.and_then(|m| m.name.clone()))
        .unwrap_or_else(|| part.rsplit('/').next().unwrap_or(part).to_string())
}

fn master_target(app: &StudioApp) -> Result<String> {
    ensure!(
        app.ui.view_mode == ViewMode::SlideMaster,
        "Open the Slide Master view first"
    );
    app.ui.master_part.clone().context("No master part is open")
}

/// Open one master tree entry in the master view.
pub(super) fn open_master_part(app: &mut StudioApp, i: usize) {
    let Some(entry) = master_parts(app.session.deck()).into_iter().nth(i) else {
        return;
    };
    app.ui.master_part = Some(entry.part);
    app.master_epoch = app.master_epoch.wrapping_add(1);
    canvas_edit::select(app, Vec::new());
    app.prepare_master_part(!app.text_ui);
}

fn insert_master(app: &mut StudioApp, placeholder: bool) -> Result<()> {
    let part = master_target(app)?;
    app.prepare_master_part(false);
    let shapes = app.master_shapes_cache.as_ref().map(|c| c.2.clone());
    let shapes = shapes.unwrap_or_default();
    let size = app.session.deck().summary().slide_size.clone();
    let xfrm = canvas_edit::free_placement(&shapes, &size, size.cx_emu / 3, size.cy_emu / 4);
    let idx = shapes
        .iter()
        .filter_map(|s| s.placeholder.as_ref()?.idx)
        .max()
        .map_or(1, |i| i + 1);
    let body = TextBody {
        paragraphs: vec![TextParagraph::default()],
        ..Default::default()
    };
    let shape = ShapeNode {
        id: 0,
        name: if placeholder {
            format!("Text Placeholder {idx}")
        } else {
            "Rectangle".into()
        },
        alt_title: None,
        alt_desc: None,
        placeholder: placeholder.then(|| PlaceholderRef {
            kind: "body".into(),
            idx: Some(idx),
        }),
        raw_xfrm: Some(xfrm),
        effective_xfrm: None,
        xml_span: Default::default(),
        style: None,
        locks: Default::default(),
        kind: ShapeKind::Shape {
            geom: Some(ShapeGeom::Preset {
                name: "rect".into(),
                av_lst: vec![],
            }),
            fill: if placeholder {
                FillSpec::None
            } else {
                super::accent()
            },
            line: None,
            effects: Default::default(),
            text: placeholder.then(|| Box::new(body)),
        },
    };
    let edit = PptxEdit::UpdateMasterLayout {
        part,
        name: None,
        background: None,
        shapes: vec![shape],
    };
    let label = if placeholder {
        "Insert placeholder"
    } else {
        "Insert shape"
    };
    app.apply_labeled_edits(&[edit], Some(label), None)?;
    Ok(())
}

/// Section and slide master commands; false when not handled.
pub fn handle_action(app: &mut StudioApp, action: ActionId) -> Result<bool> {
    use ActionId::*;
    let ko = app.ui.ko;
    match action {
        MasterRenameLayout | MasterEditBackground => {
            let part = master_target(app)?;
            let field = if action == MasterRenameLayout {
                let name = part_name(app.session.deck(), &part);
                DialogField::text("name", if ko { "이름" } else { "Name" }, name).required()
            } else {
                DialogField::color(
                    "background",
                    if ko { "배경색" } else { "Background" },
                    "#FFFFFF",
                    false,
                )
            };
            let mut state =
                DialogState::new(DialogKind::MasterRename, ko, action.label(ko), vec![field]);
            state.payload_tag = part;
            app.open_dialog(state);
        }
        MasterInsertShape => insert_master(app, false)?,
        MasterInsertPlaceholder => insert_master(app, true)?,
        AddSection => {
            let name = if ko {
                "제목 없는 구역"
            } else {
                "Untitled Section"
            };
            let field =
                DialogField::text("name", if ko { "구역 이름" } else { "Section name" }, name);
            let state = DialogState::new(
                DialogKind::SectionAdd,
                ko,
                action.label(ko),
                vec![field.required()],
            );
            app.open_dialog(state);
        }
        RenameSection => {
            let section = current_section(app)?;
            let field = DialogField::text(
                "name",
                if ko { "구역 이름" } else { "Section name" },
                section.name,
            );
            let mut state = DialogState::new(
                DialogKind::SectionRename,
                ko,
                action.label(ko),
                vec![field.required()],
            );
            state.payload_tag = section.id;
            app.open_dialog(state);
        }
        DeleteSection => delete_section(app)?,
        ToggleSectionCollapse => toggle_collapse(app, current_section(app)?.id),
        _ => return Ok(false),
    }
    Ok(true)
}

/// SectionAdd, SectionRename, ShapeRename and MasterRename dialogs.
pub fn submit_dialog(app: &mut StudioApp, state: &DialogState) -> Result<()> {
    let name = state.text("name").trim();
    match state.kind {
        DialogKind::SectionAdd => add_section(app, name)?,
        DialogKind::SectionRename => {
            ensure!(!name.is_empty(), "Enter a section name");
            let sections = app.session.deck().sections();
            let found = sections.iter().find(|s| s.id == state.payload_tag);
            let section = found.cloned().context("Section not found")?;
            let edit = PptxEdit::UpsertSection(SectionInfo {
                name: name.into(),
                ..section
            });
            app.apply_labeled_edits(&[edit], Some("Rename section"), None)?;
        }
        DialogKind::ShapeRename => {
            ensure!(!name.is_empty(), "Enter a name");
            let id = state.target_id.context("No shape")?;
            app.patch_shape_attrs(
                &state.payload_tag,
                id,
                &[("name", Some(name))],
                "Rename shape",
            )?;
        }
        DialogKind::MasterRename => {
            let (name, background) = if state.field("background").is_some() {
                let rgb =
                    parse_hex(state.text("background")).context("Enter a color such as #1F4E79")?;
                (None, Some(FillSpec::Solid(ColorSpec::Srgb(rgb, vec![]))))
            } else {
                ensure!(!name.is_empty(), "Enter a name");
                (Some(name.to_string()), None)
            };
            let label = if name.is_some() {
                "Rename layout"
            } else {
                "Master background"
            };
            let edit = PptxEdit::UpdateMasterLayout {
                part: state.payload_tag.clone(),
                name,
                background,
                shapes: vec![],
            };
            app.apply_labeled_edits(&[edit], Some(label), None)?;
        }
        _ => bail!("Unsupported dialog"),
    }
    Ok(())
}

// ---------------------------------------------------------------- Slide sorter

/// A sorter band: a section header or one row of slide indices.
enum Band {
    Header(usize),
    Cards(Vec<usize>),
}

struct Grid {
    cols: usize,
    /// Card size in cells.
    card: (u16, u16),
    /// Thumbnail size in pixels.
    thumb: (f32, f32),
    bands: Vec<Band>,
}

fn grid(
    deck: &PptxDeck,
    collapsed: &BTreeSet<String>,
    area: Rect,
    cell: (u16, u16),
) -> Option<Grid> {
    let size = &deck.summary().slide_size;
    if size.cx_emu <= 0 || size.cy_emu <= 0 || area.width < 6 || area.height < 3 {
        return None;
    }
    let (cw, ch) = (f32::from(cell.0.max(1)), f32::from(cell.1.max(1)));
    let inner = area.width - 2;
    let card_w = ((200. / cw).ceil() as u16).clamp(12.min(inner), inner);
    let cols = usize::from((inner + 2) / (card_w + 2)).max(1);
    let tw = (f32::from(card_w) * cw - 8.).floor().max(8.);
    let th = (tw * size.cy_emu as f32 / size.cx_emu as f32)
        .round()
        .max(4.);
    let card_h = ((th + 6.) / ch).ceil() as u16 + 1;
    let slides = deck.slides();
    let sections = deck.sections();
    let mut bands = vec![];
    let cards = |bands: &mut Vec<Band>, idx: Vec<usize>| {
        bands.extend(idx.chunks(cols).map(|c| Band::Cards(c.to_vec())));
    };
    let loose = slides
        .iter()
        .filter(|s| {
            !sections
                .iter()
                .any(|sec| sec.slide_ids.contains(&s.slide_id))
        })
        .map(|s| s.index)
        .collect();
    cards(&mut bands, loose);
    for (i, section) in sections.iter().enumerate() {
        bands.push(Band::Header(i));
        if !collapsed.contains(&section.id) {
            let idx = slides
                .iter()
                .filter(|s| section.slide_ids.contains(&s.slide_id))
                .map(|s| s.index)
                .collect();
            cards(&mut bands, idx);
        }
    }
    Some(Grid {
        cols,
        card: (card_w, card_h),
        thumb: (tw, th),
        bands,
    })
}

/// The visible bands from scroll, each with its row rectangle.
fn visible(grid: &Grid, area: Rect, scroll: usize) -> Vec<(usize, Rect)> {
    let mut y = area.y + 1;
    let mut out = vec![];
    for (i, band) in grid.bands.iter().enumerate().skip(scroll) {
        if y >= area.bottom() {
            break;
        }
        let h = match band {
            Band::Header(_) => 1,
            Band::Cards(_) => grid.card.1,
        };
        if y + h > area.bottom() && !out.is_empty() {
            break;
        }
        out.push((
            i,
            Rect::new(area.x + 1, y, area.width - 2, h).intersection(area),
        ));
        y += h + 1;
    }
    out
}

fn card_rect(grid: &Grid, row: Rect, col: usize) -> Rect {
    let x = row.x + col as u16 * (grid.card.0 + 2);
    Rect::new(x, row.y, grid.card.0, grid.card.1).intersection(row)
}

fn app_grid(app: &StudioApp) -> Option<Grid> {
    grid(
        app.session.deck(),
        &app.ui.collapsed_sections,
        app.layout.canvas,
        app.ui.last_cell_px,
    )
}

fn paint_sorter(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    thumbs: &mut ThumbnailCache,
    media: &mut MediaCache,
    hits: &mut HitMap<StudioHit>,
    mut budget: Option<usize>,
) -> bool {
    let area = view.layout.canvas;
    let p = view.palette;
    ctx.surf.clear(p.desk_bg);
    let Some(grid) = grid(view.deck, &view.ui.collapsed_sections, area, view.cell_px) else {
        return false;
    };
    let mut pending = false;
    let slides = view.deck.slides();
    let dragging = matches!(view.manip.drag, Some(DragKind::SorterReorder(_)));
    let [dx, dy] = view.manip.current_pt;
    let pointer = Position::new(dx as u16, dy as u16);
    let mut bar = Chrome::new(view, area, ctx, hits);
    let scroll = view
        .ui
        .sorter_scroll
        .min(grid.bands.len().saturating_sub(1));
    for (band, row) in visible(&grid, area, scroll) {
        match &grid.bands[band] {
            Band::Header(i) => {
                let Some(section) = view.deck.sections().get(*i) else {
                    continue;
                };
                let open = !view.ui.collapsed_sections.contains(&section.id);
                let chevron = Rect {
                    width: 2.min(row.width),
                    ..row
                };
                bar.register(row, StudioHit::SorterSection(*i));
                bar.register(chevron, StudioHit::SectionToggle(*i));
                bar.ctx.surf.fill_rect(bar.px(row), p.chrome_bar);
                paint_chevron(bar.ctx.surf, bar.px(chevron), open, p.ink_soft);
                let label = format!("{} ({})", section.name, section.slide_ids.len());
                let text = Rect {
                    x: row.x + 2,
                    width: row.width.saturating_sub(2),
                    ..row
                };
                bar.label(text, &label, p.ink, Secondary);
            }
            Band::Cards(idx) => {
                for (col, &i) in idx.iter().enumerate() {
                    let Some(slide) = slides.get(i) else {
                        continue;
                    };
                    let card = card_rect(&grid, row, col);
                    if card.is_empty() {
                        continue;
                    }
                    let id = slide.slide_id;
                    let hit = StudioHit::SorterSlide(id);
                    bar.register(card, hit);
                    let rect = bar.px(card);
                    let active = slide.index == view.active_slide_index;
                    let chosen = active || view.ui.selected_slide_ids.contains(&id);
                    let bg = if bar.hover == Some(hit) {
                        Some(p.accent_soft_hover)
                    } else {
                        chosen.then_some(p.accent_soft)
                    };
                    if let Some(bg) = bg {
                        bar.ctx.surf.fill_rounded_rect(rect, 4., bg);
                    }
                    let (tw, th) = grid.thumb;
                    let (left, top) = (rect[0] + ((rect[2] - tw) / 2.).floor(), rect[1] + 3.);
                    bar.ctx.surf.shadow([left, top, tw, th], 1.);
                    let (epoch, size) = (view.slide_epoch(id), (tw as u32, th as u32));
                    // Cache hits are free; each miss spends one unit of the budget.
                    let pix = match thumbs.get_cached((epoch, id, size.0, size.1)) {
                        Some(pix) => Some(pix),
                        None if budget == Some(0) => {
                            pending = true;
                            None
                        }
                        None => {
                            budget = budget.map(|b| b - 1);
                            thumbs.get_or_render_with_media(
                                view.deck,
                                epoch,
                                studio_media_key(view.session_id, view.media_epoch),
                                id,
                                size.0,
                                size.1,
                                bar.ctx.fonts,
                                bar.ctx.swash,
                                media,
                            )
                        }
                    };
                    match pix {
                        Some(pix) => bar.ctx.surf.draw_pixmap(
                            pix.as_ref().as_ref(),
                            Transform::from_translate(left, top),
                            FilterQuality::Nearest,
                            1.,
                            None,
                        ),
                        None => bar.ctx.surf.fill_rect([left, top, tw, th], p.paper_bg),
                    }
                    if slide.hidden {
                        bar.ctx
                            .surf
                            .fill_rect([left, top, tw, th], [12, 16, 24, 105]);
                        bar.ctx.surf.draw_line(
                            [left, top + th],
                            [left + tw, top],
                            2.,
                            p.badge_amber,
                        );
                    }
                    let (line, color) = match (active, chosen) {
                        (true, _) => (3., p.accent),
                        (false, true) => (2., p.accent),
                        _ => (1., p.border),
                    };
                    bar.ctx.surf.stroke_rounded_rect(
                        [left - line / 2., top - line / 2., tw + line, th + line],
                        1.,
                        line,
                        color,
                    );
                    let mut label = Rect {
                        y: card.bottom() - 1,
                        height: 1,
                        ..card
                    };
                    let number = (slide.index + 1).to_string();
                    let w = bar.width(&number, Secondary) + 1;
                    let ink = if active { p.accent } else { p.ink_soft };
                    bar.label(columns(&mut label, w), &number, ink, Secondary);
                    if slide.hidden {
                        let badge = columns(&mut label, 2);
                        bar.ctx
                            .surf
                            .fill_rounded_rect(bar.px(badge), 4., p.chrome_bar);
                        bar.center(badge, "H", p.ink, ScaleBadge);
                        columns(&mut label, 1);
                    }
                    let title = slide.title.as_deref().unwrap_or_default();
                    bar.label(label, title, p.ink, Secondary);
                    if dragging && card.contains(pointer) {
                        let after = pointer.x >= card.x + card.width / 2;
                        let x = if after {
                            rect[0] + rect[2] + 2.
                        } else {
                            rect[0] - 5.
                        };
                        bar.ctx.surf.fill_rect([x, rect[1], 3., rect[3]], p.accent);
                    }
                }
            }
        }
    }
    pending
}

/// Mouse and keys of the sorter canvas.
pub(super) fn sorter_event(app: &mut StudioApp, event: &Event) -> Result<bool> {
    match event {
        Event::Mouse(m) => sorter_mouse(app, *m),
        Event::Key(k) => sorter_key(app, *k),
        _ => Ok(false),
    }
}

fn open_normal(app: &mut StudioApp, id: u32) {
    app.select_slide(id);
    app.ui.selected_slide_ids.clear();
    app.set_view_mode(ViewMode::Normal);
}

fn sorter_mouse(app: &mut StudioApp, m: MouseEvent) -> Result<bool> {
    use MouseButton::Left;
    use MouseEventKind::*;
    let pos = Position::new(m.column, m.row);
    let cell = [f32::from(pos.x), f32::from(pos.y)];
    match m.kind {
        ScrollUp | ScrollDown if app.layout.canvas.contains(pos) => {
            let bands = app_grid(app).map_or(0, |g| g.bands.len());
            app.ui.sorter_scroll = match m.kind {
                ScrollDown => (app.ui.sorter_scroll + 1).min(bands.saturating_sub(1)),
                _ => app.ui.sorter_scroll.saturating_sub(1),
            };
            app.mark_dirty(DirtySlots::CANVAS);
            Ok(true)
        }
        Down(Left) => {
            let Some(StudioHit::SorterSlide(id)) = app.hits.hit(pos.x, pos.y) else {
                return Ok(false);
            };
            let ctrl = m.modifiers.contains(KeyModifiers::CONTROL);
            let shift = m.modifiers.contains(KeyModifiers::SHIFT);
            let now = Instant::now();
            let again = SORTER_CLICK.get().is_some_and(|(last, at)| {
                last == id && now.duration_since(at) < Duration::from_millis(450)
            });
            if again && !ctrl && !shift {
                SORTER_CLICK.set(None);
                open_normal(app, id);
                return Ok(true);
            }
            SORTER_CLICK.set(Some((id, now)));
            click_slide(app, id, ctrl, shift);
            if !ctrl && !shift {
                app.manip.drag = Some(DragKind::SorterReorder(id));
                app.manip.anchor_pt = cell;
                app.manip.current_pt = cell;
            }
            Ok(true)
        }
        Drag(Left) if matches!(app.manip.drag, Some(DragKind::SorterReorder(_))) => {
            app.manip.current_pt = cell;
            app.mark_dirty_preserve_hits(DirtySlots::CANVAS);
            Ok(true)
        }
        Up(Left) => {
            let Some(DragKind::SorterReorder(id)) = app.manip.drag else {
                return Ok(false);
            };
            app.manip.drag = None;
            app.mark_dirty(DirtySlots::CANVAS);
            if app.manip.anchor_pt == cell {
                return Ok(true);
            }
            let Some(StudioHit::SorterSlide(target)) = app.hits.hit(pos.x, pos.y) else {
                return Ok(true);
            };
            let rect = app.hits.find_rect(|h| *h == StudioHit::SorterSlide(target));
            let after = rect.is_some_and(|r| pos.x >= r.x + r.width / 2);
            reorder_slide(app, id, target, after)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Move one slide just before or after another.
fn reorder_slide(app: &mut StudioApp, id: u32, target: u32, after: bool) -> Result<()> {
    if id == target {
        return Ok(());
    }
    let deck = app.session.deck();
    let pos = |x: u32| deck.slides().iter().position(|s| s.slide_id == x);
    let (Some(from), Some(to)) = (pos(id), pos(target)) else {
        return Ok(());
    };
    let index = if to > from { to - 1 } else { to } + usize::from(after);
    if index == from {
        return Ok(());
    }
    let edit = PptxEdit::ReorderSlide {
        slide_id: id,
        index,
    };
    app.apply_labeled_edits(&[edit], Some("Move slide"), None)?;
    app.select_slide(id);
    Ok(())
}

fn sorter_key(app: &mut StudioApp, k: KeyEvent) -> Result<bool> {
    use KeyCode::*;
    let n = app.session.deck().slides().len();
    let Some(last) = n.checked_sub(1) else {
        return Ok(false);
    };
    let grid = app_grid(app);
    let cols = grid.as_ref().map_or(1, |g| g.cols);
    let cur = app.current_slide_index();
    let next = match k.code {
        Enter => {
            open_normal(app, app.ui.selected_slide_id);
            return Ok(true);
        }
        Char('a' | 'A') if k.modifiers.contains(KeyModifiers::CONTROL) => {
            let all = app.session.deck().slides().iter().map(|s| s.slide_id);
            app.ui.selected_slide_ids = all.collect();
            return Ok(true);
        }
        Esc if !app.ui.selected_slide_ids.is_empty() => {
            app.ui.selected_slide_ids.clear();
            return Ok(true);
        }
        // Alt and Ctrl arrows keep their slide commands.
        _ if k
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) =>
        {
            return Ok(false)
        }
        Left => cur.saturating_sub(1),
        Right => (cur + 1).min(last),
        Up => cur.saturating_sub(cols),
        Down => (cur + cols).min(last),
        Home => 0,
        End => last,
        _ => return Ok(false),
    };
    let id = app.session.deck().slides()[next].slide_id;
    click_slide(app, id, false, k.modifiers.contains(KeyModifiers::SHIFT));
    // Scroll the band that holds the slide into view.
    if let Some(grid) = grid {
        let band = grid
            .bands
            .iter()
            .position(|b| matches!(b, Band::Cards(idx) if idx.contains(&next)));
        let shown = visible(&grid, app.layout.canvas, app.ui.sorter_scroll);
        if let Some(band) = band.filter(|b| !shown.iter().any(|(i, _)| i == b)) {
            app.ui.sorter_scroll = if band < app.ui.sorter_scroll {
                band
            } else {
                band + 1 - shown.len().clamp(1, band + 1)
            };
        }
    }
    Ok(true)
}

/// A slide press: Ctrl toggles it, Shift selects the range from the active
/// slide, and a plain press selects it alone.
pub(super) fn click_slide(app: &mut StudioApp, id: u32, ctrl: bool, shift: bool) {
    let current = app.ui.selected_slide_id;
    let mut chosen = std::mem::take(&mut app.ui.selected_slide_ids);
    if ctrl {
        if chosen.is_empty() {
            chosen.insert(current);
        }
        if chosen.insert(id) {
            app.select_slide(id);
        } else {
            chosen.remove(&id);
            if let Some(&next) = chosen.iter().next().filter(|_| id == current) {
                app.select_slide(next);
            }
        }
    } else if shift {
        let order: Vec<u32> = app
            .session
            .deck()
            .slides()
            .iter()
            .map(|s| s.slide_id)
            .collect();
        let pos = |x: u32| order.iter().position(|o| *o == x);
        if let (Some(a), Some(b)) = (pos(current), pos(id)) {
            chosen = order[a.min(b)..=a.max(b)].iter().copied().collect();
        }
        app.select_slide(id);
    } else {
        chosen.clear();
        app.select_slide(id);
    }
    app.ui.selected_slide_ids = chosen;
}

// ---------------------------------------------------------------- Slide master

/// The slide's size in points.
pub(super) fn slide_pt(deck: &PptxDeck) -> (f32, f32) {
    let size = &deck.summary().slide_size;
    (size.cx_emu as f32 / EMU, size.cy_emu as f32 / EMU)
}

/// The master view's viewport: the canvas below its one-row banner, fitted.
pub(super) fn master_viewport(
    canvas: Rect,
    cell: (u16, u16),
    w_pt: f32,
    h_pt: f32,
) -> SlideViewport {
    let body = Rect {
        y: canvas.y.saturating_add(1),
        height: canvas.height.saturating_sub(1),
        ..canvas
    };
    SlideViewport::compute(body, cell, w_pt, h_pt, 1., true)
}

fn paint_master(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    media: &mut MediaCache,
    hits: &mut HitMap<StudioHit>,
) {
    let area = view.layout.canvas;
    let p = view.palette;
    let ko = view.ui.ko;
    ctx.surf.clear(p.desk_bg);
    let Some(part) = view.ui.master_part.as_deref() else {
        return;
    };
    if area.height < 3 {
        return;
    }
    let (w_pt, h_pt) = slide_pt(view.deck);
    let vp = master_viewport(area, view.cell_px, w_pt, h_pt);
    let (cw, ch) = (f32::from(view.cell_px.0), f32::from(view.cell_px.1));
    let origin = [f32::from(area.x) * cw, f32::from(area.y) * ch];
    let [x, y, w, h] = vp.slide_rect_px;
    let dst = [x - origin[0], y - origin[1], w, h];
    ctx.surf.shadow(dst, 2.);
    ctx.surf.fill_rect(dst, [255; 4]);
    if let Some(scene) = view.master_scene {
        let key = studio_media_key(view.session_id, view.media_epoch);
        render_scene_to_surface(
            scene, view.deck, key, media, ctx.fonts, ctx.swash, ctx.surf, dst,
        );
    }
    canvas_edit::paint_master_marks(view, &vp, origin, ctx.surf);
    let mut bar = Chrome::new(view, area, ctx, hits);
    let body = Rect {
        y: area.y + 1,
        height: area.height - 1,
        ..area
    };
    for s in view.master_shapes.unwrap_or_default() {
        let (Some(ph), Some(x)) = (&s.placeholder, canvas_edit::transform(s)) else {
            continue;
        };
        let [px, py] = vp.pt_to_px([x.off_x as f32 / EMU, x.off_y as f32 / EMU]);
        let label = if ph.kind.is_empty() {
            "obj"
        } else {
            ph.kind.as_str()
        };
        let width = bar.width(label, ScaleBadge) + 1;
        let r = Rect::new((px / cw).ceil() as u16, (py / ch).ceil() as u16, width, 1);
        let r = r.intersection(body);
        if !r.is_empty() {
            bar.label(r, label, p.muted, ScaleBadge);
        }
    }
    let banner = Rect { height: 1, ..area };
    bar.ctx.surf.fill_rect(bar.px(banner), p.chrome_bar);
    let mut text = banner.inner(Margin::new(1, 0));
    let close = ActionId::CloseMasterView.label(ko);
    let w = bar.width(close, Secondary) + 2;
    if text.width > w + 20 {
        let r = trailing(&mut text, w);
        bar.button(
            r,
            StudioHit::Action(ActionId::CloseMasterView),
            close,
            false,
        );
    }
    let name = part_name(view.deck, part);
    let title = if ko {
        format!("슬라이드 마스터 — {name}")
    } else {
        format!("Slide Master — {name}")
    };
    bar.label(text, &title, p.ink, Secondary);
}

/// The canvas of the slide sorter and slide master views. True when
/// thumbnails over budget wait for another frame.
pub(super) fn paint_view_canvas(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    thumbs: &mut ThumbnailCache,
    media: &mut MediaCache,
    hits: &mut HitMap<StudioHit>,
    budget: Option<usize>,
) -> bool {
    match view.ui.view_mode {
        ViewMode::SlideSorter => paint_sorter(view, ctx, thumbs, media, hits, budget),
        ViewMode::SlideMaster => {
            paint_master(view, ctx, media, hits);
            false
        }
        _ => {
            ctx.surf.clear(view.palette.desk_bg);
            false
        }
    }
}
