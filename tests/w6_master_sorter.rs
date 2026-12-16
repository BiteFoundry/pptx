//! Stage 3B-1: slide sorter, slide master, Selection pane, sections, rulers
//! and guides, ink, and the view switchers, driven through the same input
//! router and painters as the running Studio.
use anyhow::{Context, Result};
use bitefoundry_pptx::{AnimationNode, PptxEdit, ShapeGeom, ShapeKind, ShapeNode};
use pptx_cli::{
    render::scene::hidden_shape_ids,
    studio::{
        dialogs::DialogKind, geom::DrawTool, input::handle_event, ActionId, DrawerKind, EditMode,
        ResizeHandle, RibbonTabId, SlideViewport, StudioApp, StudioHit, ViewMode,
    },
};
use ratatui::{
    crossterm::event::{
        Event,
        KeyCode::{self, *},
        KeyEvent, KeyModifiers as Mods, MouseButton, MouseEvent, MouseEventKind,
    },
    layout::Rect,
};
use std::collections::BTreeSet;

const AREA: Rect = Rect::new(0, 0, 200, 48);
const CELL: (u16, u16) = (9, 18);
const LEFT: MouseButton = MouseButton::Left;
const EMU: f32 = 12700.;

fn key(app: &mut StudioApp, code: KeyCode, mods: Mods) {
    handle_event(app, Event::Key(KeyEvent::new(code, mods)), AREA);
}

fn paste(app: &mut StudioApp, text: &str) {
    handle_event(app, Event::Paste(text.into()), AREA);
}

fn mouse(app: &mut StudioApp, kind: MouseEventKind, (column, row): (u16, u16), modifiers: Mods) {
    let ev = MouseEvent {
        kind,
        column,
        row,
        modifiers,
    };
    handle_event(app, Event::Mouse(ev), AREA);
}

fn render(app: &mut StudioApp) -> Vec<u8> {
    app.render_pixel_rgba(AREA, CELL).expect("pixel frame").2
}

fn frame(app: &mut StudioApp) {
    render(app);
}

fn text_frame(app: &mut StudioApp) -> String {
    let backend = ratatui::backend::TestBackend::new(AREA.width, AREA.height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|f| app.draw_text(f).unwrap()).unwrap();
    let buffer = terminal.backend().buffer();
    buffer.content.iter().map(|c| c.symbol()).collect()
}

fn find(app: &StudioApp, hit: StudioHit) -> Option<Rect> {
    app.hits.find_rect(|h| *h == hit)
}

/// A cell where the hit is on top.
fn cell_of(app: &StudioApp, hit: StudioHit) -> (u16, u16) {
    let r = find(app, hit).unwrap_or_else(|| panic!("no hit for {hit:?}"));
    for y in r.y..r.bottom() {
        for x in r.x..r.right() {
            if app.hits.hit(x, y) == Some(hit) {
                return (x, y);
            }
        }
    }
    panic!("{hit:?} is covered")
}

fn click(app: &mut StudioApp, hit: StudioHit, mods: Mods) {
    let at = cell_of(app, hit);
    mouse(app, MouseEventKind::Down(LEFT), at, mods);
    mouse(app, MouseEventKind::Up(LEFT), at, mods);
}

fn drag(app: &mut StudioApp, from: (u16, u16), to: (u16, u16)) {
    mouse(app, MouseEventKind::Down(LEFT), from, Mods::NONE);
    mouse(app, MouseEventKind::Drag(LEFT), to, Mods::NONE);
    mouse(app, MouseEventKind::Up(LEFT), to, Mods::NONE);
}

/// Replace the focused dialog field and submit it.
fn submit(app: &mut StudioApp, kind: DialogKind, text: &str) {
    assert!(
        matches!(&app.ui.edit_mode, EditMode::Dialog(d) if d.kind == kind),
        "expected a {kind:?} dialog"
    );
    key(app, End, Mods::NONE);
    for _ in 0..40 {
        key(app, Backspace, Mods::NONE);
    }
    paste(app, text);
    key(app, Enter, Mods::NONE);
    assert!(matches!(app.ui.edit_mode, EditMode::Normal));
}

fn no_errors(app: &StudioApp) {
    assert!(app.toasts.is_empty(), "{:?}", app.toasts.current());
}

/// A blank deck with n slides, painted once.
fn deck(n: usize) -> Result<StudioApp> {
    let mut app = StudioApp::blank(false, false)?;
    while app.session.deck().slides().len() < n {
        app.perform_action(ActionId::NewSlide);
    }
    app.select_slide_by_index(0);
    frame(&mut app);
    Ok(app)
}

fn order(app: &StudioApp) -> Vec<u32> {
    let slides = app.session.deck().slides();
    slides.iter().map(|s| s.slide_id).collect()
}

fn shapes(app: &StudioApp) -> Vec<ShapeNode> {
    app.session.deck().shapes(app.ui.selected_slide_id).unwrap()
}

fn shape(app: &StudioApp, id: u32) -> ShapeNode {
    shapes(app).into_iter().find(|s| s.id == id).unwrap()
}

fn text_box(app: &mut StudioApp, text: &str) -> u32 {
    app.perform_action(ActionId::InsertTextBox);
    paste(app, text);
    key(app, Enter, Mods::CONTROL);
    app.ui.selected_shape_id.unwrap()
}

fn slide_pt(app: &StudioApp) -> (f32, f32) {
    let size = &app.session.deck().summary().slide_size;
    (size.cx_emu as f32 / EMU, size.cy_emu as f32 / EMU)
}

fn cell_at(app: &StudioApp, vp: &SlideViewport, pt: [f32; 2]) -> (u16, u16) {
    let [x, y] = vp.pt_to_px(pt);
    let (w, h) = app.ui.last_cell_px;
    ((x / f32::from(w)) as u16, (y / f32::from(h)) as u16)
}

/// The cell over a slide point in the Normal view.
fn slide_cell(app: &StudioApp, fx: f32, fy: f32) -> (u16, u16) {
    let (w, h) = slide_pt(app);
    cell_at(app, &app.viewport, [w * fx, h * fy])
}

fn names(app: &StudioApp) -> Vec<String> {
    let sections = app.session.deck().sections();
    sections.iter().map(|s| s.name.clone()).collect()
}

#[test]
fn sorter_selects_reorders_with_undo_and_opens_slides() -> Result<()> {
    let mut app = deck(4)?;
    let ids = order(&app);
    app.perform_action(ActionId::ViewSlideSorter);
    frame(&mut app);
    assert_eq!(app.ui.view_mode, ViewMode::SlideSorter);
    for id in &ids {
        assert!(find(&app, StudioHit::SorterSlide(*id)).is_some());
    }
    click(&mut app, StudioHit::SorterSlide(ids[1]), Mods::NONE);
    assert_eq!(app.ui.selected_slide_id, ids[1]);
    assert!(app.ui.selected_slide_ids.is_empty());
    click(&mut app, StudioHit::SorterSlide(ids[3]), Mods::CONTROL);
    assert_eq!(app.ui.selected_slide_ids, BTreeSet::from([ids[1], ids[3]]));
    assert_eq!(app.ui.selected_slide_id, ids[3]);
    click(&mut app, StudioHit::SorterSlide(ids[0]), Mods::SHIFT);
    assert_eq!(app.ui.selected_slide_ids, ids.iter().copied().collect());
    frame(&mut app);

    // Drag the last card onto the left half of the first.
    let from = cell_of(&app, StudioHit::SorterSlide(ids[3]));
    let to = cell_of(&app, StudioHit::SorterSlide(ids[0]));
    mouse(&mut app, MouseEventKind::Down(LEFT), from, Mods::NONE);
    mouse(&mut app, MouseEventKind::Drag(LEFT), to, Mods::NONE);
    frame(&mut app);
    mouse(&mut app, MouseEventKind::Up(LEFT), to, Mods::NONE);
    no_errors(&app);
    assert_eq!(order(&app), [ids[3], ids[0], ids[1], ids[2]]);
    app.perform_action(ActionId::Undo);
    assert_eq!(order(&app), ids);
    app.perform_action(ActionId::Redo);
    assert_eq!(order(&app), [ids[3], ids[0], ids[1], ids[2]]);
    app.perform_action(ActionId::Undo);
    frame(&mut app);

    // Read-only decks keep their order.
    app.read_only = true;
    let from = cell_of(&app, StudioHit::SorterSlide(ids[1]));
    let to = cell_of(&app, StudioHit::SorterSlide(ids[3]));
    drag(&mut app, from, (to.0 + 20, to.1));
    assert_eq!(order(&app), ids);
    assert!(!app.toasts.is_empty());
    app.read_only = false;
    frame(&mut app);

    // Keys move the active card, and Enter opens it.
    click(&mut app, StudioHit::SorterSlide(ids[0]), Mods::NONE);
    key(&mut app, Right, Mods::NONE);
    assert_eq!(app.ui.selected_slide_id, ids[1]);
    key(&mut app, Right, Mods::SHIFT);
    assert_eq!(app.ui.selected_slide_ids, BTreeSet::from([ids[1], ids[2]]));
    key(&mut app, Char('a'), Mods::CONTROL);
    assert_eq!(app.ui.selected_slide_ids.len(), 4);
    key(&mut app, Enter, Mods::NONE);
    assert_eq!(app.ui.view_mode, ViewMode::Normal);
    assert_eq!(app.ui.selected_slide_id, ids[2]);

    // A double click opens the slide in the Normal view.
    app.perform_action(ActionId::ViewSlideSorter);
    frame(&mut app);
    click(&mut app, StudioHit::SorterSlide(ids[3]), Mods::NONE);
    click(&mut app, StudioHit::SorterSlide(ids[3]), Mods::NONE);
    assert_eq!(app.ui.view_mode, ViewMode::Normal);
    assert_eq!(app.ui.selected_slide_id, ids[3]);
    Ok(())
}

#[test]
fn sections_add_rename_collapse_and_delete_with_undo() -> Result<()> {
    let mut app = deck(4)?;
    let ids = order(&app);
    app.select_slide(ids[2]);
    app.perform_action(ActionId::AddSection);
    submit(&mut app, DialogKind::SectionAdd, "Finale");
    no_errors(&app);
    let sections = app.session.deck().sections().to_vec();
    assert_eq!(names(&app), ["Default Section", "Finale"]);
    assert_eq!(sections[0].slide_ids, ids[..2]);
    assert_eq!(sections[1].slide_ids, ids[2..]);
    assert_ne!(sections[0].id, sections[1].id);

    // Filmstrip headers collapse and expand their slides.
    frame(&mut app);
    assert!(find(&app, StudioHit::SectionHeader(0)).is_some());
    click(&mut app, StudioHit::SectionToggle(1), Mods::NONE);
    assert!(app.ui.collapsed_sections.contains(&sections[1].id));
    frame(&mut app);
    assert!(find(&app, StudioHit::FilmstripSlide(ids[3])).is_none());
    click(&mut app, StudioHit::SectionToggle(1), Mods::NONE);
    frame(&mut app);
    assert!(find(&app, StudioHit::FilmstripSlide(ids[3])).is_some());

    app.select_slide(ids[3]);
    app.perform_action(ActionId::RenameSection);
    submit(&mut app, DialogKind::SectionRename, "Ending");
    assert_eq!(names(&app), ["Default Section", "Ending"]);

    // Ctrl-click in the filmstrip builds a selection for a new section.
    app.select_slide(ids[0]);
    frame(&mut app);
    click(&mut app, StudioHit::FilmstripSlide(ids[0]), Mods::NONE);
    click(&mut app, StudioHit::FilmstripSlide(ids[1]), Mods::CONTROL);
    assert_eq!(app.ui.selected_slide_ids, BTreeSet::from([ids[0], ids[1]]));
    app.perform_action(ActionId::AddSection);
    submit(&mut app, DialogKind::SectionAdd, "Intro");
    assert_eq!(names(&app), ["Intro", "Ending"]);
    assert!(app.ui.selected_slide_ids.is_empty());

    // Removing a section keeps its slides in the one before it.
    app.select_slide(ids[2]);
    app.perform_action(ActionId::DeleteSection);
    no_errors(&app);
    assert_eq!(names(&app), ["Intro"]);
    assert_eq!(app.session.deck().sections()[0].slide_ids, ids);
    assert_eq!(order(&app), ids);
    app.perform_action(ActionId::Undo);
    assert_eq!(names(&app), ["Intro", "Ending"]);

    let ending = app.session.deck().sections()[1].id.clone();
    app.perform_action(ActionId::ToggleSectionCollapse);
    assert!(app.ui.collapsed_sections.contains(&ending));
    app.perform_action(ActionId::ToggleSectionCollapse);
    assert!(app.ui.collapsed_sections.is_empty());

    // Sorter headers select their section.
    app.perform_action(ActionId::ViewSlideSorter);
    frame(&mut app);
    click(&mut app, StudioHit::SorterSection(1), Mods::NONE);
    assert_eq!(app.ui.selected_slide_ids, BTreeSet::from([ids[2], ids[3]]));
    click(&mut app, StudioHit::SectionToggle(1), Mods::NONE);
    frame(&mut app);
    assert!(find(&app, StudioHit::SorterSlide(ids[3])).is_none());
    Ok(())
}

/// The first a:off and a:ext after a shape's name in a part.
fn frame_of(app: &StudioApp, name: &str) -> Option<[i64; 4]> {
    let part = app.ui.master_part.as_deref()?;
    let bytes = app.session.deck().read_part_cached(part).ok()?;
    let xml = String::from_utf8_lossy(&bytes);
    let rest = &xml[xml.find(&format!("name=\"{name}\""))?..];
    let num = |tag: &str, attr: &str| -> Option<i64> {
        let at = &rest[rest.find(tag)?..];
        let at = &at[at.find(&format!("{attr}=\""))? + attr.len() + 2..];
        at[..at.find('"')?].parse().ok()
    };
    Some([
        num("<a:off", "x")?,
        num("<a:off", "y")?,
        num("<a:ext", "cx")?,
        num("<a:ext", "cy")?,
    ])
}

fn master_xml(app: &StudioApp) -> String {
    let part = app.ui.master_part.as_deref().unwrap();
    let bytes = app.session.deck().read_part_cached(part).unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The master view's cell over a slide point: the canvas below its banner.
fn master_cell(app: &StudioApp, pt: [f32; 2]) -> (u16, u16) {
    let canvas = app.layout.canvas;
    let body = Rect {
        y: canvas.y + 1,
        height: canvas.height - 1,
        ..canvas
    };
    let (w, h) = slide_pt(app);
    let vp = SlideViewport::compute(body, app.ui.last_cell_px, w, h, 1., true);
    cell_at(app, &vp, pt)
}

#[test]
fn slide_master_view_edits_layouts_with_undo_and_read_only() -> Result<()> {
    let mut app = deck(1)?;
    app.perform_action(ActionId::ViewSlideMaster);
    frame(&mut app);
    assert_eq!(app.ui.view_mode, ViewMode::SlideMaster);
    assert!(find(&app, StudioHit::Action(ActionId::CloseMasterView)).is_some());
    let deck = app.session.deck();
    let master = deck.masters()[0].part_path.clone();
    let layout = deck.masters()[0].layout_parts[0].clone();
    click(&mut app, StudioHit::MasterPart(0), Mods::NONE);
    assert_eq!(app.ui.master_part.as_deref(), Some(master.as_str()));
    click(&mut app, StudioHit::MasterPart(1), Mods::NONE);
    assert_eq!(app.ui.master_part.as_deref(), Some(layout.as_str()));

    app.perform_action(ActionId::MasterRenameLayout);
    submit(&mut app, DialogKind::MasterRename, "Hero");
    no_errors(&app);
    let layouts = app.session.deck().layouts();
    let named = layouts.iter().find(|l| l.part_path == layout);
    assert_eq!(named.and_then(|l| l.name.as_deref()), Some("Hero"));
    app.perform_action(ActionId::MasterEditBackground);
    submit(&mut app, DialogKind::MasterRename, "#336699");
    no_errors(&app);
    assert!(master_xml(&app).contains("336699"));

    app.perform_action(ActionId::MasterInsertShape);
    app.perform_action(ActionId::MasterInsertPlaceholder);
    no_errors(&app);
    let before = frame_of(&app, "Rectangle").context("inserted shape")?;
    assert!(master_xml(&app).contains("type=\"body\""));

    // Drag the shape right by a few cells, then nudge it.
    frame(&mut app);
    let center = [
        (before[0] + before[2] / 2) as f32 / EMU,
        (before[1] + before[3] / 2) as f32 / EMU,
    ];
    let at = master_cell(&app, center);
    mouse(&mut app, MouseEventKind::Down(LEFT), at, Mods::NONE);
    mouse(
        &mut app,
        MouseEventKind::Drag(LEFT),
        (at.0 + 4, at.1),
        Mods::NONE,
    );
    frame(&mut app);
    mouse(
        &mut app,
        MouseEventKind::Up(LEFT),
        (at.0 + 4, at.1),
        Mods::NONE,
    );
    no_errors(&app);
    let moved = frame_of(&app, "Rectangle").unwrap();
    assert!(moved[0] > before[0], "{before:?} -> {moved:?}");
    assert_eq!(
        (moved[1], moved[2], moved[3]),
        (before[1], before[2], before[3])
    );
    key(&mut app, Right, Mods::NONE);
    let nudged = frame_of(&app, "Rectangle").unwrap();
    assert_eq!(nudged[0], moved[0] + 4 * 12700);
    app.perform_action(ActionId::Undo);
    assert_eq!(frame_of(&app, "Rectangle").unwrap(), moved);
    app.perform_action(ActionId::Undo);
    assert_eq!(frame_of(&app, "Rectangle").unwrap(), before);

    // Read-only decks refuse master edits.
    app.read_only = true;
    frame(&mut app);
    let xml = master_xml(&app);
    app.perform_action(ActionId::MasterInsertShape);
    assert!(!app.toasts.is_empty());
    drag(&mut app, at, (at.0 + 6, at.1));
    key(&mut app, Right, Mods::NONE);
    assert_eq!(master_xml(&app), xml);

    // Close returns to the Normal view.
    app.read_only = false;
    click(
        &mut app,
        StudioHit::Action(ActionId::CloseMasterView),
        Mods::NONE,
    );
    assert_eq!(app.ui.view_mode, ViewMode::Normal);
    Ok(())
}

#[test]
fn selection_pane_toggles_renames_and_reorders() -> Result<()> {
    let mut app = deck(1)?;
    let a = text_box(&mut app, "Alpha");
    let b = text_box(&mut app, "Beta");
    app.perform_action(ActionId::ToggleSelectionPane);
    frame(&mut app);
    assert_eq!(
        app.right_drawer.as_ref().map(|d| d.kind),
        Some(DrawerKind::Selection)
    );
    let rows: Vec<u32> = shapes(&app).iter().rev().map(|s| s.id).collect();
    assert_eq!(rows[..2], [b, a]);
    for i in 0..rows.len() {
        assert!(find(&app, StudioHit::SelectionRow(i)).is_some());
    }
    click(&mut app, StudioHit::SelectionRow(1), Mods::NONE);
    assert_eq!(app.ui.selected_shape_id, Some(a));
    assert_eq!(app.ui.selection_selected, 1);

    let part = app.session.deck().slides()[0].part_path.clone();
    let hidden = |app: &StudioApp| hidden_shape_ids(app.session.deck(), &part).contains(&a);
    click(&mut app, StudioHit::SelectionEye(a), Mods::NONE);
    assert!(hidden(&app));
    frame(&mut app);
    click(&mut app, StudioHit::SelectionEye(a), Mods::NONE);
    assert!(!hidden(&app));

    frame(&mut app);
    click(&mut app, StudioHit::SelectionLock(a), Mods::NONE);
    assert!(shape(&app, a).locks.no_move);
    app.perform_action(ActionId::Undo);
    assert!(!shape(&app, a).locks.no_move);

    frame(&mut app);
    click(&mut app, StudioHit::SelectionRename(a), Mods::NONE);
    submit(&mut app, DialogKind::ShapeRename, "Logo");
    assert_eq!(shape(&app, a).name, "Logo");

    frame(&mut app);
    click(&mut app, StudioHit::SelectionMoveUp(a), Mods::NONE);
    no_errors(&app);
    assert_eq!(shapes(&app).last().map(|s| s.id), Some(a));
    frame(&mut app);
    click(&mut app, StudioHit::SelectionMoveDown(a), Mods::NONE);
    assert_eq!(shapes(&app).last().map(|s| s.id), Some(b));

    // Keys act on the focused row.
    click(&mut app, StudioHit::SelectionRow(0), Mods::NONE);
    assert_eq!(app.ui.selected_shape_id, Some(b));
    key(&mut app, KeyCode::Down, Mods::NONE);
    assert_eq!(app.ui.selected_shape_id, Some(a));
    key(&mut app, Char(']'), Mods::NONE);
    assert_eq!(shapes(&app).last().map(|s| s.id), Some(a));
    assert_eq!(app.ui.selection_selected, 0);
    key(&mut app, KeyCode::Down, Mods::ALT);
    assert_eq!(shapes(&app).last().map(|s| s.id), Some(b));
    key(&mut app, Char('h'), Mods::NONE);
    assert!(hidden(&app));
    key(&mut app, Char('l'), Mods::NONE);
    assert!(shape(&app, a).locks.no_move);
    key(&mut app, F(2), Mods::NONE);
    submit(&mut app, DialogKind::ShapeRename, "Mark");
    assert_eq!(shape(&app, a).name, "Mark");
    no_errors(&app);

    // The text view lists the same rows.
    let mut text = StudioApp::blank(false, true)?;
    text.perform_action(ActionId::ToggleSelectionPane);
    assert!(text_frame(&mut text).contains("Selection ("));
    Ok(())
}

#[test]
fn rulers_create_move_and_remove_guides_and_gridlines_paint() -> Result<()> {
    let mut app = deck(1)?;
    app.perform_action(ActionId::ToggleRulers);
    frame(&mut app);
    let top = cell_of(&app, StudioHit::RulerH);
    let left = cell_of(&app, StudioHit::RulerV);
    let mid = slide_cell(&app, 0.5, 0.5);
    drag(&mut app, (top.0 + 10, top.1), mid);
    assert_eq!(app.ui.guides_h_pt.len(), 1);
    assert!(app.ui.show_guides);
    let y = app.ui.guides_h_pt[0];
    let (_, h) = slide_pt(&app);
    assert!((y - h / 2.).abs() < h / 8., "{y}");

    frame(&mut app);
    let grip = cell_of(&app, StudioHit::GuideLineH(0));
    drag(&mut app, grip, (grip.0, grip.1 + 3));
    assert!(app.ui.guides_h_pt[0] > y);
    frame(&mut app);
    let grip = cell_of(&app, StudioHit::GuideLineH(0));
    drag(&mut app, grip, (grip.0, 0));
    assert!(app.ui.guides_h_pt.is_empty());

    frame(&mut app);
    drag(&mut app, (left.0, left.1 + 6), mid);
    assert_eq!(app.ui.guides_v_pt.len(), 1);
    frame(&mut app);
    assert!(find(&app, StudioHit::GuideLineV(0)).is_some());

    let plain = render(&mut app);
    app.perform_action(ActionId::ToggleGridlines);
    assert_ne!(render(&mut app), plain);
    Ok(())
}

#[test]
fn moved_shapes_snap_to_guides() -> Result<()> {
    let mut app = deck(1)?;
    let id = text_box(&mut app, "Snap");
    frame(&mut app);
    let x = shape(&app, id).raw_xfrm.context("frame")?;
    let left = x.off_x as f32 / EMU;
    let cell_pt = f32::from(app.ui.last_cell_px.0) / app.viewport.scale_px_per_pt;
    let guide = left + cell_pt + 1.5;
    app.ui.guides_v_pt = vec![guide];
    app.ui.show_guides = true;
    app.ui.snap_enabled = true;
    frame(&mut app);
    let mid = [
        (x.off_x + x.ext_cx / 2) as f32 / EMU,
        (x.off_y + x.ext_cy / 2) as f32 / EMU,
    ];
    let at = cell_at(&app, &app.viewport, mid);
    drag(&mut app, at, (at.0 + 1, at.1));
    no_errors(&app);
    let moved = shape(&app, id).raw_xfrm.unwrap();
    assert_eq!(
        moved.off_x,
        (guide * EMU).round() as i64,
        "{x:?} -> {moved:?}"
    );
    Ok(())
}

fn line_width(s: &ShapeNode) -> Option<i64> {
    match &s.kind {
        ShapeKind::Shape {
            geom: Some(ShapeGeom::Custom { .. }),
            line: Some(line),
            ..
        } => line.width_emu,
        _ => None,
    }
}

#[test]
fn ink_pen_highlighter_and_eraser_are_undoable() -> Result<()> {
    let mut app = deck(1)?;
    let n = shapes(&app).len();
    let a = slide_cell(&app, 0.3, 0.3);
    let stroke = |app: &mut StudioApp, (x, y): (u16, u16)| {
        mouse(app, MouseEventKind::Down(LEFT), (x, y), Mods::NONE);
        mouse(app, MouseEventKind::Drag(LEFT), (x + 6, y + 1), Mods::NONE);
        frame(app);
        mouse(app, MouseEventKind::Drag(LEFT), (x + 12, y + 3), Mods::NONE);
        mouse(app, MouseEventKind::Up(LEFT), (x + 12, y + 3), Mods::NONE);
    };

    app.ui.draw_tool = DrawTool::Pen;
    stroke(&mut app, a);
    no_errors(&app);
    let pen = shapes(&app).last().cloned().unwrap();
    assert_eq!(shapes(&app).len(), n + 1);
    assert_eq!(pen.name, "Ink Pen");
    assert_eq!(line_width(&pen), Some(2 * 12700));
    assert!(app.ui.draw_draft_pt.is_empty());
    app.perform_action(ActionId::Undo);
    assert_eq!(shapes(&app).len(), n);
    app.perform_action(ActionId::Redo);
    assert_eq!(shapes(&app).len(), n + 1);

    frame(&mut app);
    app.ui.draw_tool = DrawTool::Highlighter;
    let b = slide_cell(&app, 0.3, 0.7);
    stroke(&mut app, b);
    let marker = shapes(&app).last().cloned().unwrap();
    assert_eq!(marker.name, "Ink Highlighter");
    assert_eq!(line_width(&marker), Some(12 * 12700));

    // The eraser removes the pen stroke under it, and undo brings it back.
    frame(&mut app);
    app.ui.draw_tool = DrawTool::Eraser;
    mouse(&mut app, MouseEventKind::Down(LEFT), a, Mods::NONE);
    mouse(&mut app, MouseEventKind::Up(LEFT), a, Mods::NONE);
    let left: Vec<String> = shapes(&app).iter().map(|s| s.name.clone()).collect();
    assert!(!left.contains(&"Ink Pen".to_string()), "{left:?}");
    assert!(left.contains(&"Ink Highlighter".to_string()));
    app.perform_action(ActionId::Undo);
    assert!(shapes(&app).iter().any(|s| s.id == pen.id));

    // Read-only decks take no ink.
    app.read_only = true;
    frame(&mut app);
    app.ui.draw_tool = DrawTool::Pen;
    let count = shapes(&app).len();
    let c = slide_cell(&app, 0.6, 0.3);
    stroke(&mut app, c);
    assert_eq!(shapes(&app).len(), count);
    assert!(!app.toasts.is_empty());
    Ok(())
}

#[test]
fn status_switcher_focus_pill_badges_and_narrow_status() -> Result<()> {
    let mut app = deck(2)?;
    click(
        &mut app,
        StudioHit::StatusViewMode(ViewMode::SlideSorter),
        Mods::NONE,
    );
    assert_eq!(app.ui.view_mode, ViewMode::SlideSorter);
    frame(&mut app);
    click(
        &mut app,
        StudioHit::StatusViewMode(ViewMode::SlideMaster),
        Mods::NONE,
    );
    assert_eq!(app.ui.view_mode, ViewMode::SlideMaster);
    frame(&mut app);
    click(
        &mut app,
        StudioHit::StatusViewMode(ViewMode::Normal),
        Mods::NONE,
    );
    assert_eq!(app.ui.view_mode, ViewMode::Normal);
    frame(&mut app);
    let capture = app.ui.mouse_capture;
    click(&mut app, StudioHit::StatusMouseCapture, Mods::NONE);
    assert_ne!(app.ui.mouse_capture, capture);

    app.perform_action(ActionId::ViewFocus);
    frame(&mut app);
    click(&mut app, StudioHit::FocusExit, Mods::NONE);
    assert_eq!(app.ui.view_mode, ViewMode::Normal);

    // Badges number animated shapes while the Animations tab is open.
    let id = text_box(&mut app, "Animated");
    app.ui.active_tab = RibbonTabId::Animations;
    frame(&mut app);
    let canvas = app.layout.canvas;
    let crop = |rgba: &[u8]| -> Vec<u8> {
        let stride = usize::from(AREA.width) * usize::from(CELL.0) * 4;
        let rows = usize::from(canvas.y) * usize::from(CELL.1)
            ..usize::from(canvas.bottom()) * usize::from(CELL.1);
        rows.flat_map(|y| {
            let x = y * stride + usize::from(canvas.x) * usize::from(CELL.0) * 4;
            rgba[x..x + usize::from(canvas.width) * usize::from(CELL.0) * 4].to_vec()
        })
        .collect()
    };
    let plain = crop(&render(&mut app));
    let edit = PptxEdit::UpsertAnimation {
        slide_id: app.ui.selected_slide_id,
        animation: AnimationNode {
            target_shape_id: id,
            duration_ms: 500,
            ..Default::default()
        },
    };
    app.apply_deck_edits(&[edit], None)?;
    assert_eq!(app.layout.canvas, canvas);
    let badged = crop(&render(&mut app));
    assert_eq!(app.layout.canvas, canvas);
    assert_ne!(plain, badged);

    // A narrow status bar drops the switcher and keeps every hit inside.
    let narrow = Rect::new(0, 0, 70, 30);
    app.render_pixel_rgba(narrow, CELL).expect("pixel frame");
    assert!(find(&app, StudioHit::StatusViewMode(ViewMode::Normal)).is_none());
    for (r, hit) in app.hits.entries() {
        assert_eq!(r.intersection(narrow), *r, "{hit:?}");
    }
    Ok(())
}

#[test]
fn text_view_frame_handles_and_keys_resize_and_rotate() -> Result<()> {
    let mut app = deck(1)?;
    let id = text_box(&mut app, "Frame");
    app.text_ui = true;
    let before = shape(&app, id).raw_xfrm.context("frame")?;
    key(&mut app, Right, Mods::SHIFT);
    let wider = shape(&app, id).raw_xfrm.unwrap();
    assert_eq!(wider.ext_cx, before.ext_cx + 4 * 12700);
    key(&mut app, Right, Mods::CONTROL);
    assert_eq!(shape(&app, id).raw_xfrm.unwrap().rot_60k, 15 * 60_000);
    key(&mut app, Left, Mods::ALT);
    assert_eq!(shape(&app, id).raw_xfrm.unwrap().rot_60k, 0);
    app.perform_action(ActionId::Undo);
    assert_eq!(shape(&app, id).raw_xfrm.unwrap().rot_60k, 15 * 60_000);

    // A handle drag in the text view resizes through the slide card.
    let grip = Rect::new(150, 30, 1, 1);
    app.hits
        .push(grip, StudioHit::TextShapeHandle(id, ResizeHandle::SE));
    let x = shape(&app, id).raw_xfrm.unwrap();
    mouse(&mut app, MouseEventKind::Down(LEFT), (150, 30), Mods::NONE);
    mouse(&mut app, MouseEventKind::Drag(LEFT), (156, 32), Mods::NONE);
    mouse(&mut app, MouseEventKind::Up(LEFT), (156, 32), Mods::NONE);
    no_errors(&app);
    let resized = shape(&app, id).raw_xfrm.unwrap();
    assert!(resized.ext_cx > x.ext_cx, "{x:?} -> {resized:?}");

    app.read_only = true;
    key(&mut app, Right, Mods::SHIFT);
    assert_eq!(shape(&app, id).raw_xfrm.unwrap(), resized);
    Ok(())
}
