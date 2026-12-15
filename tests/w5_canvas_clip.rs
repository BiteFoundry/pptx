//! Stage 3A-1 canvas editing and clipboard contracts.
use anyhow::Result;
use bitefoundry_pptx::{
    ColorSpec, FillSpec, GraphicFrameKind, HyperlinkAction, PptxEdit, ShapeGeom, ShapeKind,
    ShapeNode, TextBody, Transform2D,
};
use pptx_cli::{
    render::TableCellHit,
    studio::{
        canvas_edit::{
            self, begin_draw_shape, capture_format, flip_selected, rotate_selected_90,
            toggle_lock_selected,
        },
        clipboard::{html_to_body, ClipboardIo, MemoryClipboard, PasteMode, StudioClipboard},
        input::handle_event,
        ActionId, EditMode, FormatPainterMode, SlideViewport, StudioApp, StudioHit,
    },
};
use ratatui::{
    crossterm::event::{
        Event, KeyCode as K, KeyEvent, KeyModifiers as Mods, MouseButton, MouseEvent,
        MouseEventKind as M,
    },
    layout::Rect,
};

const PT: i64 = 12700;
const AREA: Rect = Rect::new(0, 0, 960, 540);
const LEFT: M = M::Down(MouseButton::Left);

fn shape(x: i64, y: i64) -> Transform2D {
    Transform2D {
        off_x: x * PT,
        off_y: y * PT,
        ext_cx: 100 * PT,
        ext_cy: 60 * PT,
        ..Default::default()
    }
}

/// A 960x540 canvas where pixel column c is slide point c + 0.5.
fn workspace(xs: &[Transform2D]) -> Result<StudioApp> {
    let mut app = StudioApp::blank(false, false)?;
    let slide_id = app.ui.selected_slide_id;
    for x in xs {
        app.perform_action(ActionId::InsertRect);
        let shape_id = app.ui.selected_shape_id.unwrap();
        app.apply_deck_edits(
            &[PptxEdit::MoveResizeRotateShape {
                slide_id,
                shape_id,
                xfrm: *x,
            }],
            None,
        )?;
    }
    app.ui.last_cell_px = (1, 1);
    app.layout.canvas = AREA;
    app.viewport = SlideViewport::fullscreen(AREA, (1, 1), 960., 540.);
    app.hits.push(AREA, StudioHit::CanvasStage);
    Ok(app)
}

fn nodes(app: &StudioApp) -> Vec<ShapeNode> {
    app.session.deck().shapes(app.ui.selected_slide_id).unwrap()
}

fn node(app: &StudioApp, id: u32) -> ShapeNode {
    nodes(app).into_iter().find(|s| s.id == id).unwrap()
}

fn xfrm(app: &StudioApp, id: u32) -> Transform2D {
    node(app, id).raw_xfrm.unwrap()
}

fn body(app: &StudioApp, id: u32) -> TextBody {
    match node(app, id).kind {
        ShapeKind::Shape {
            text: Some(body), ..
        } => *body,
        _ => TextBody::default(),
    }
}

fn text(body: &TextBody) -> String {
    body.paragraphs
        .iter()
        .map(|p| {
            p.runs
                .iter()
                .map(|r| if r.line_break { "\n" } else { r.text.as_str() })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn mouse(app: &mut StudioApp, kind: M, [column, row]: [u16; 2], modifiers: Mods) {
    let event = Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers,
    });
    handle_event(app, event, AREA);
}

fn click(app: &mut StudioApp, p: [u16; 2]) {
    mouse(app, LEFT, p, Mods::NONE);
    mouse(app, M::Up(MouseButton::Left), p, Mods::NONE);
}

fn drag(app: &mut StudioApp, from: [u16; 2], to: [u16; 2], mods: Mods) {
    mouse(app, LEFT, from, Mods::NONE);
    mouse(app, M::Drag(MouseButton::Left), to, mods);
    mouse(app, M::Up(MouseButton::Left), to, mods);
}

fn key(app: &mut StudioApp, code: K, mods: Mods) {
    handle_event(app, Event::Key(KeyEvent::new(code, mods)), AREA);
}

fn typed(app: &mut StudioApp, s: &str) {
    for c in s.chars() {
        key(app, K::Char(c), Mods::NONE);
    }
}

/// Canvas-edit routing as Stage 3A-2 will hand it scroll events.
fn canvas(app: &mut StudioApp, kind: M, [column, row]: [u16; 2], modifiers: Mods) {
    let event = Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers,
    });
    canvas_edit::handle_event(app, &event);
}

#[test]
fn empty_caret_bold_styles_only_new_text_and_draft_undo_stays_local() -> Result<()> {
    let mut app = workspace(&[shape(100, 100)])?;
    let id = nodes(&app)[0].id;
    click(&mut app, [150, 130]);
    key(&mut app, K::Enter, Mods::NONE);
    assert!(app.manip.text_draft.is_some());
    let before = (app.deck_epoch, app.session.can_undo());
    typed(&mut app, "ab");
    key(&mut app, K::Char('b'), Mods::CONTROL);
    typed(&mut app, "cd");
    key(&mut app, K::Char('z'), Mods::CONTROL);
    let undone = app.draft.clone();
    assert!(
        undone.len() < 4 && "abcd".starts_with(&undone),
        "{undone:?}"
    );
    key(&mut app, K::Char('y'), Mods::CONTROL);
    assert_eq!(app.draft, "abcd");
    key(&mut app, K::Char('z'), Mods::CONTROL);
    assert_eq!(app.draft, undone);
    key(&mut app, K::Char('Z'), Mods::CONTROL | Mods::SHIFT);
    assert_eq!(app.draft, "abcd");
    assert_eq!((app.deck_epoch, app.session.can_undo()), before);
    key(&mut app, K::Enter, Mods::CONTROL);
    assert!(matches!(app.ui.edit_mode, EditMode::Normal));
    let runs: Vec<_> = body(&app, id).paragraphs[0]
        .runs
        .iter()
        .map(|r| (r.text.clone(), r.style.bold == Some(true)))
        .collect();
    assert_eq!(runs, [("ab".to_owned(), false), ("cd".to_owned(), true)]);
    Ok(())
}

#[test]
fn escape_discards_the_draft_and_ctrl_enter_commits() -> Result<()> {
    let mut app = workspace(&[shape(100, 100)])?;
    let id = nodes(&app)[0].id;
    click(&mut app, [150, 130]);
    key(&mut app, K::Enter, Mods::NONE);
    typed(&mut app, "gone");
    let before = (app.deck_epoch, app.session.can_undo());
    key(&mut app, K::Esc, Mods::NONE);
    assert!(matches!(app.ui.edit_mode, EditMode::Normal));
    assert!(app.manip.text_draft.is_none());
    assert_eq!(app.ui.selected_shape_id, Some(id));
    assert_eq!((app.deck_epoch, app.session.can_undo()), before);
    assert_eq!(text(&body(&app, id)), "");
    key(&mut app, K::Enter, Mods::NONE);
    typed(&mut app, "kept");
    // A mini-toolbar press formats the draft selection and leaves the draft open.
    key(&mut app, K::Char('a'), Mods::CONTROL);
    app.hits.push(
        Rect::new(0, 0, 3, 1),
        StudioHit::MiniToolbarAction(ActionId::ToggleItalic),
    );
    canvas(&mut app, LEFT, [1, 0], Mods::NONE);
    assert!(app.manip.text_draft.as_ref().unwrap().selection.is_some());
    assert!(canvas_edit::keeps_draft(Some(StudioHit::Action(
        ActionId::ToggleBold
    ))));
    assert!(!canvas_edit::keeps_draft(Some(StudioHit::Action(
        ActionId::InsertRect
    ))));
    key(&mut app, K::Enter, Mods::CONTROL);
    assert!(matches!(app.ui.edit_mode, EditMode::Normal));
    let body = body(&app, id);
    assert_eq!(text(&body), "kept");
    assert_eq!(body.paragraphs[0].runs[0].style.italic, Some(true));
    assert!(app.deck_epoch > before.0);
    Ok(())
}

#[test]
fn mini_toolbar_and_scrollbars_register_their_hits() -> Result<()> {
    let area = Rect::new(0, 0, 160, 48);
    let mut app = StudioApp::blank(false, false)?;
    app.perform_action(ActionId::InsertRect);
    let id = app.ui.selected_shape_id.unwrap();
    app.render_pixel_rgba(area, (8, 16)).unwrap();
    let x = xfrm(&app, id);
    let center = [x.off_x + x.ext_cx / 2, x.off_y + x.ext_cy / 2].map(|v| v as f32 / PT as f32);
    let [px, py] = app.viewport.pt_to_px(center);
    let (column, row) = ((px / 8.) as u16, (py / 16.) as u16);
    for kind in [LEFT, M::Up(MouseButton::Left)] {
        let event = Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: Mods::NONE,
        });
        handle_event(&mut app, event, area);
    }
    app.render_pixel_rgba(area, (8, 16)).unwrap();
    let bar = |app: &StudioApp, hit: StudioHit| app.hits.find_rect(|h| *h == hit).is_some();
    assert!(bar(
        &app,
        StudioHit::MiniToolbarAction(ActionId::ToggleBold)
    ));
    assert!(bar(
        &app,
        StudioHit::MiniToolbarAction(ActionId::FormatPainter)
    ));
    assert!(!bar(&app, StudioHit::CanvasScrollbarH));
    for _ in 0..5 {
        app.perform_action(ActionId::ZoomIn);
    }
    app.render_pixel_rgba(area, (8, 16)).unwrap();
    assert!(bar(&app, StudioHit::CanvasScrollbarH) && bar(&app, StudioHit::CanvasScrollbarV));
    Ok(())
}

#[test]
fn tab_and_shift_tab_change_the_paragraph_level_within_0_to_8() -> Result<()> {
    let mut app = workspace(&[shape(100, 100)])?;
    let id = nodes(&app)[0].id;
    click(&mut app, [150, 130]);
    key(&mut app, K::Enter, Mods::NONE);
    typed(&mut app, "level");
    for _ in 0..10 {
        key(&mut app, K::Tab, Mods::NONE);
    }
    key(&mut app, K::Enter, Mods::CONTROL);
    assert_eq!(body(&app, id).paragraphs[0].level, 8);
    key(&mut app, K::Enter, Mods::NONE);
    key(&mut app, K::BackTab, Mods::SHIFT);
    key(&mut app, K::Enter, Mods::CONTROL);
    assert_eq!(body(&app, id).paragraphs[0].level, 7);
    key(&mut app, K::Enter, Mods::NONE);
    for _ in 0..10 {
        key(&mut app, K::BackTab, Mods::SHIFT);
    }
    key(&mut app, K::Enter, Mods::CONTROL);
    assert_eq!(body(&app, id).paragraphs[0].level, 0);
    assert_eq!(text(&body(&app, id)), "level");
    Ok(())
}

fn cells(app: &mut StudioApp, id: u32) -> Vec<TableCellHit> {
    let slide = app.ui.selected_slide_id;
    let scene = app.ensure_scene(slide).unwrap();
    scene
        .table_cells
        .iter()
        .filter(|c| c.shape_id == id)
        .cloned()
        .collect()
}

/// A point of cell (row, col) in slide points; `u`, `v` in 0..=1 across the cell.
fn cell_point(cells: &[TableCellHit], row: usize, col: usize, [u, v]: [f32; 2]) -> [f32; 2] {
    let c = cells.iter().find(|c| (c.row, c.col) == (row, col)).unwrap();
    let [x, y, w, h] = c.rect_pt;
    let [a, b, cc, d, e, f] = c.transform;
    let (px, py) = (x + w * u, y + h * v);
    [a * px + cc * py + e, b * px + d * py + f]
}

fn cell_of(p: [f32; 2]) -> [u16; 2] {
    p.map(|v| v.floor() as u16)
}

#[test]
fn table_soft_break_range_drag_and_border_drags() -> Result<()> {
    let mut app = workspace(&[])?;
    let slide = app.ui.selected_slide_id;
    pptx_cli::studio::popovers::table_grid_insert(&mut app, 3, 3)?;
    let id = app.ui.selected_shape_id.unwrap();
    let grid = cells(&mut app, id);
    click(&mut app, cell_of(cell_point(&grid, 0, 0, [0.5, 0.5])));
    assert_eq!(app.ui.table_cell, Some((id, 0, 0)));
    typed(&mut app, "A");
    key(&mut app, K::Enter, Mods::SHIFT);
    typed(&mut app, "B");
    assert_eq!(app.ui.table_cell, Some((id, 0, 0)));
    key(&mut app, K::Enter, Mods::CONTROL);
    let table = app.session.deck().tables(slide)?[0].1.clone();
    assert_eq!(text(&table.rows[0].cells[0].text), "A\nB");

    // A drag that leaves the edited cell selects a range of cells.
    let grid = cells(&mut app, id);
    mouse(
        &mut app,
        LEFT,
        cell_of(cell_point(&grid, 0, 0, [0.3, 0.7])),
        Mods::NONE,
    );
    assert!(app.manip.text_draft.is_some());
    let to = cell_of(cell_point(&grid, 1, 1, [0.5, 0.5]));
    mouse(&mut app, M::Drag(MouseButton::Left), to, Mods::NONE);
    mouse(&mut app, M::Up(MouseButton::Left), to, Mods::NONE);
    assert_eq!(app.ui.table_selection, Some((id, (0, 0), (1, 1))));
    assert!(app.manip.text_draft.is_none());

    // The border between the first two columns trades their widths.
    let border = cell_point(&grid, 2, 1, [0., 0.5]);
    let from = [border[0].round() as u16, border[1] as u16];
    drag(&mut app, from, [from[0] + 20, from[1]], Mods::NONE);
    let after = app.session.deck().tables(slide)?[0].1.clone();
    assert_eq!(after.cols_emu[0], table.cols_emu[0] + 20 * PT);
    assert_eq!(after.cols_emu[1], table.cols_emu[1] - 20 * PT);
    assert_eq!(after.cols_emu[2], table.cols_emu[2]);

    // A row border sets the row above it, never below 10pt.
    let grid = cells(&mut app, id);
    let top = cell_point(&grid, 0, 0, [0.5, 0.]);
    let line = cell_point(&grid, 1, 0, [0.5, 0.]);
    let rendered = line[1] - top[1];
    let from = [line[0] as u16, line[1].round() as u16];
    drag(&mut app, from, [from[0], from[1] + 30], Mods::NONE);
    let rows = app.session.deck().tables(slide)?[0].1.rows.clone();
    let expected = ((rendered + 30.) * PT as f32).round() as i64;
    assert!((rows[0].height_emu - expected).abs() <= PT, "{rows:?}");
    let grid = cells(&mut app, id);
    let line = cell_point(&grid, 1, 0, [0.5, 0.]);
    let from = [line[0] as u16, line[1].round() as u16];
    drag(
        &mut app,
        from,
        [from[0], from[1].saturating_sub(300)],
        Mods::NONE,
    );
    let rows = app.session.deck().tables(slide)?[0].1.rows.clone();
    assert_eq!(rows[0].height_emu, 127_000);
    Ok(())
}

#[test]
fn locks_flips_rotation_drawn_shapes_and_yellow_handles() -> Result<()> {
    let mut app = workspace(&[shape(100, 100)])?;
    app.ui.snap_enabled = false;
    let id = nodes(&app)[0].id;
    click(&mut app, [120, 110]);
    toggle_lock_selected(&mut app)?;
    assert!(node(&app, id).locks.no_move && node(&app, id).locks.no_rot);
    drag(&mut app, [170, 140], [220, 190], Mods::NONE);
    key(&mut app, K::Right, Mods::NONE);
    assert_eq!(xfrm(&app, id), shape(100, 100));
    assert!(rotate_selected_90(&mut app, true).is_err());
    toggle_lock_selected(&mut app)?;
    assert!(!node(&app, id).locks.no_move);

    flip_selected(&mut app, true)?;
    assert!(xfrm(&app, id).flip_h && !xfrm(&app, id).flip_v);
    rotate_selected_90(&mut app, true)?;
    assert_eq!(xfrm(&app, id).rot_60k, 5_400_000);
    rotate_selected_90(&mut app, false)?;
    rotate_selected_90(&mut app, false)?;
    assert_eq!(xfrm(&app, id).rot_60k, 16_200_000);

    begin_draw_shape(&mut app, "roundRect");
    drag(&mut app, [300, 300], [500, 400], Mods::NONE);
    let drawn = nodes(&app).last().unwrap().clone();
    assert_ne!(drawn.id, id);
    let ShapeKind::Shape {
        geom: Some(ShapeGeom::Preset { name, .. }),
        ..
    } = &drawn.kind
    else {
        panic!("{:?}", drawn.kind)
    };
    assert_eq!(name, "roundRect");
    let x = drawn.raw_xfrm.unwrap();
    assert_eq!((x.ext_cx, x.ext_cy), (200 * PT, 100 * PT));

    // A click without a drag drops the default 144x90pt shape.
    begin_draw_shape(&mut app, "star5");
    click(&mut app, [600, 50]);
    let x = nodes(&app).last().unwrap().raw_xfrm.unwrap();
    assert_eq!((x.ext_cx, x.ext_cy), (144 * PT, 90 * PT));

    // roundRect's handle sits on the top edge, 1/6 of the short side in.
    app.ui.selected_shape_id = Some(drawn.id);
    app.manip.selected_ids = [drawn.id].into();
    drag(&mut app, [317, 300], [341, 300], Mods::NONE);
    let ShapeKind::Shape {
        geom: Some(ShapeGeom::Preset { av_lst, .. }),
        ..
    } = node(&app, drawn.id).kind
    else {
        panic!()
    };
    assert_eq!(av_lst, [("adj".to_owned(), "val 41000".to_owned())]);
    assert_eq!(xfrm(&app, drawn.id), x_of(&drawn));
    Ok(())
}

fn x_of(node: &ShapeNode) -> Transform2D {
    node.raw_xfrm.unwrap()
}

#[test]
fn multi_selection_moves_and_scales_together_and_ctrl_d_repeats_the_offset() -> Result<()> {
    let mut app = workspace(&[shape(100, 100), shape(300, 200)])?;
    app.ui.snap_enabled = false;
    let [a, b] = [nodes(&app)[0].id, nodes(&app)[1].id];
    click(&mut app, [150, 130]);
    mouse(&mut app, LEFT, [350, 230], Mods::SHIFT);
    mouse(&mut app, M::Up(MouseButton::Left), [350, 230], Mods::SHIFT);
    assert_eq!(app.manip.selected_ids, [a, b].into());
    drag(&mut app, [160, 140], [180, 160], Mods::NONE);
    assert_eq!(
        (xfrm(&app, a), xfrm(&app, b)),
        (shape(120, 120), shape(320, 220))
    );

    // Shift keeps the dominant axis only.
    drag(&mut app, [170, 150], [210, 160], Mods::SHIFT);
    assert_eq!(
        (xfrm(&app, a), xfrm(&app, b)),
        (shape(160, 120), shape(360, 220))
    );

    // The SE handle of the combined box scales both shapes from its NW corner.
    drag(&mut app, [460, 280], [610, 360], Mods::NONE);
    let (xa, xb) = (xfrm(&app, a), xfrm(&app, b));
    assert_eq!((xa.off_x, xa.off_y), (160 * PT, 120 * PT));
    assert_eq!((xa.ext_cx, xa.ext_cy), (150 * PT, 90 * PT));
    assert_eq!((xb.off_x, xb.off_y), (460 * PT, 270 * PT));
    assert_eq!((xb.ext_cx, xb.ext_cy), (150 * PT, 90 * PT));

    // Ctrl+D offsets 15pt, then repeats however far the copy was moved.
    click(&mut app, [200, 150]);
    assert_eq!(app.manip.selected_ids, [a].into());
    key(&mut app, K::Char('d'), Mods::CONTROL);
    let first = app.ui.selected_shape_id.unwrap();
    assert_ne!(first, a);
    let c = xfrm(&app, first);
    assert_eq!((c.off_x, c.off_y), (175 * PT, 135 * PT));
    drag(&mut app, [300, 215], [340, 240], Mods::NONE);
    let c = xfrm(&app, first);
    assert_eq!((c.off_x, c.off_y), (215 * PT, 160 * PT));
    key(&mut app, K::Char('d'), Mods::CONTROL);
    let second = app.ui.selected_shape_id.unwrap();
    assert!(second != first && second != a);
    let c = xfrm(&app, second);
    assert_eq!((c.off_x, c.off_y), (270 * PT, 200 * PT));
    Ok(())
}

fn picture(app: &StudioApp, slide: u32) -> Option<Vec<u8>> {
    let deck = app.session.deck();
    deck.shapes(slide).ok()?.iter().find_map(|s| match &s.kind {
        ShapeKind::Picture { part_path, .. } => deck.package().read_part(part_path).ok(),
        _ => None,
    })
}

#[test]
fn slides_and_shapes_paste_losslessly_into_a_new_deck() -> Result<()> {
    let mut clip = StudioClipboard::new(MemoryClipboard::default());
    let mut source = workspace(&[])?;
    let slide = source.ui.selected_slide_id;
    let mut pixels = tiny_skia::Pixmap::new(8, 8).unwrap();
    pixels.fill(tiny_skia::Color::from_rgba8(200, 30, 40, 255));
    let bytes = pixels.encode_png()?;
    source.apply_deck_edits(
        &[PptxEdit::AddPicture {
            slide_id: slide,
            bytes: bytes.clone(),
            xfrm: shape(100, 100),
            alt_desc: Some("red".into()),
            svg_bytes: None,
            alt_title: None,
            crop: None,
            effects: Default::default(),
        }],
        None,
    )?;
    source.perform_action(ActionId::InsertChart);
    key(&mut source, K::Enter, Mods::NONE);
    assert_eq!(nodes(&source).len(), 2);
    source.select_slide(slide);
    clip.perform_action(&mut source, ActionId::Copy)?;

    let mut target = StudioApp::blank(false, false)?;
    assert_eq!(target.current_slide_id(), Some(slide));
    clip.perform_action(&mut target, ActionId::Paste)?;
    let deck = target.session.deck();
    let ids: Vec<u32> = deck.slides().iter().map(|s| s.slide_id).collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    let pasted = target.current_slide_id().unwrap();
    assert_eq!(pasted, ids[1]);
    assert_eq!(picture(&target, pasted), Some(bytes.clone()));
    assert!(deck
        .shapes(pasted)?
        .iter()
        .any(|s| matches!(s.kind, ShapeKind::GraphicFrame(GraphicFrameKind::Chart(_)))));
    assert!(target.session.can_undo());
    target.perform_action(ActionId::Undo);
    assert_eq!(target.session.deck().slides().len(), 1);

    // Shapes keep their media and get fresh ids beside the target's own shapes.
    let pic = nodes(&source)[0].id;
    source.ui.selected_shape_id = Some(pic);
    clip.perform_action(&mut source, ActionId::Copy)?;
    let mut target = workspace(&[shape(400, 300)])?;
    let own = nodes(&target)[0].id;
    clip.perform_action(&mut target, ActionId::Paste)?;
    let shapes = nodes(&target);
    assert_eq!(shapes.len(), 2);
    assert_ne!(shapes[1].id, own);
    assert_eq!(target.ui.selected_shape_id, Some(shapes[1].id));
    assert_eq!(picture(&target, slide), Some(bytes));
    assert_eq!(x_of(&shapes[1]), shape(118, 118));
    target.perform_action(ActionId::Undo);
    assert_eq!(nodes(&target).len(), 1);
    Ok(())
}

#[test]
fn paste_special_plain_text_and_html_runs() -> Result<()> {
    let mut clip = StudioClipboard::new(MemoryClipboard::default());
    let mut app = workspace(&[shape(100, 100)])?;
    click(&mut app, [150, 130]);
    key(&mut app, K::Enter, Mods::NONE);
    typed(&mut app, "Loud");
    key(&mut app, K::Char('a'), Mods::CONTROL);
    key(&mut app, K::Char('b'), Mods::CONTROL);
    key(&mut app, K::Enter, Mods::CONTROL);
    let id = nodes(&app)[0].id;
    assert_eq!(body(&app, id).paragraphs[0].runs[0].style.bold, Some(true));
    clip.perform_action(&mut app, ActionId::Copy)?;
    clip.paste_special(&mut app, PasteMode::PlainText)?;
    let pasted = app.ui.selected_shape_id.unwrap();
    assert_ne!(pasted, id);
    let runs = body(&app, pasted).paragraphs[0].runs.clone();
    assert_eq!(text(&body(&app, pasted)), "Loud");
    assert!(runs.iter().all(|r| r.style.bold != Some(true)));
    assert!(clip.paste_special(&mut app, PasteMode::Picture).is_err());

    let html = r#"<html><head><style>p{color:red}</style></head><body><!--StartFragment--><p><b>Bold</b> and <i>it</i> <a href="https://example.com/a?x=1&amp;y=2">link</a><script>alert(1)</script> <a href="javascript:alert(2)">bad</a></p><ul><li>one</li></ul><!--EndFragment--></body></html>"#;
    let parsed = html_to_body(html);
    let runs = &parsed.paragraphs[0].runs;
    assert_eq!(text(&parsed), "Bold and it link bad\none");
    assert!(!text(&parsed).contains("alert"));
    assert_eq!(runs[0].style.bold, Some(true));
    assert_eq!(runs[2].style.italic, Some(true));
    let link = runs.iter().find(|r| r.text == "link").unwrap();
    assert_eq!(
        link.hyperlink,
        Some(HyperlinkAction::External(
            "https://example.com/a?x=1&y=2".into()
        ))
    );
    assert!(runs
        .iter()
        .find(|r| r.text == "bad")
        .unwrap()
        .hyperlink
        .is_none());

    let mut io = MemoryClipboard::default();
    io.html = Some(html.into());
    io.set_text("Bold and it link bad\none")?;
    let mut outside = StudioClipboard::new(io);
    let before = nodes(&app).len();
    outside.perform_action(&mut app, ActionId::Paste)?;
    assert_eq!(nodes(&app).len(), before + 1);
    let id = app.ui.selected_shape_id.unwrap();
    let body = body(&app, id);
    assert_eq!(text(&body), "Bold and it link bad\none");
    let runs = &body.paragraphs[0].runs;
    assert_eq!(runs[0].style.bold, Some(true));
    let link = runs.iter().find(|r| r.text == "link").unwrap();
    assert_eq!(
        link.hyperlink,
        Some(HyperlinkAction::External(
            "https://example.com/a?x=1&y=2".into()
        ))
    );
    Ok(())
}

fn fill(app: &StudioApp, id: u32) -> FillSpec {
    match node(app, id).kind {
        ShapeKind::Shape { fill, .. } => fill,
        _ => FillSpec::None,
    }
}

#[test]
fn format_painter_single_applies_once_and_locked_until_escape() -> Result<()> {
    let mut app = workspace(&[
        shape(100, 100),
        shape(300, 100),
        shape(500, 100),
        shape(700, 100),
    ])?;
    let ids: Vec<u32> = nodes(&app).iter().map(|s| s.id).collect();
    let red = FillSpec::Solid(ColorSpec::Srgb([200, 30, 40], vec![]));
    let mut source = node(&app, ids[0]);
    if let ShapeKind::Shape { fill, .. } = &mut source.kind {
        *fill = red.clone();
    }
    let slide_id = app.ui.selected_slide_id;
    app.apply_deck_edits(
        &[PptxEdit::UpdateShape {
            slide_id,
            shape: Box::new(source),
        }],
        None,
    )?;
    assert_eq!(fill(&app, ids[0]), red);
    let plain = fill(&app, ids[1]);
    assert_ne!(plain, red);

    click(&mut app, [150, 130]);
    capture_format(&mut app, false)?;
    assert_eq!(app.ui.format_painter, FormatPainterMode::Single);
    click(&mut app, [350, 130]);
    assert_eq!(fill(&app, ids[1]), red);
    assert_eq!(app.ui.format_painter, FormatPainterMode::Off);
    click(&mut app, [550, 130]);
    assert_eq!(fill(&app, ids[2]), plain);
    app.perform_action(ActionId::Undo);
    assert_eq!(fill(&app, ids[1]), plain);

    click(&mut app, [160, 140]);
    capture_format(&mut app, true)?;
    click(&mut app, [560, 140]);
    click(&mut app, [760, 140]);
    assert_eq!((fill(&app, ids[2]), fill(&app, ids[3])), (red.clone(), red));
    assert_eq!(app.ui.format_painter, FormatPainterMode::Locked);
    key(&mut app, K::Esc, Mods::NONE);
    assert_eq!(app.ui.format_painter, FormatPainterMode::Off);
    click(&mut app, [350, 140]);
    assert_eq!(fill(&app, ids[1]), plain);
    Ok(())
}

#[test]
fn ctrl_scroll_zooms_around_the_cursor_and_scrolls_pan() -> Result<()> {
    let mut app = workspace(&[])?;
    let at = [480u16, 270];
    let px = [480.5, 270.5];
    let under = app.viewport.px_to_pt(px);
    canvas(&mut app, M::ScrollUp, at, Mods::CONTROL);
    assert!(!app.ui.zoom_fit && app.ui.zoom > 1.);
    let kept = app.viewport.px_to_pt(px);
    assert!((kept[0] - under[0]).abs() < 0.01 && (kept[1] - under[1]).abs() < 0.01);
    canvas(&mut app, M::ScrollUp, at, Mods::CONTROL);
    let zoom = app.ui.zoom;
    canvas(&mut app, M::ScrollDown, at, Mods::CONTROL);
    assert!(app.ui.zoom < zoom);
    canvas(&mut app, M::ScrollUp, at, Mods::CONTROL);

    let pan = app.ui.pan_pt;
    let moved = |app: &StudioApp, d: [f32; 2]| {
        (0..2).all(|i| (app.ui.pan_pt[i] - pan[i] - d[i]).abs() < 1e-3)
    };
    canvas(&mut app, M::ScrollDown, at, Mods::SHIFT);
    assert!(moved(&app, [24., 0.]), "{:?}", app.ui.pan_pt);
    canvas(&mut app, M::ScrollDown, at, Mods::NONE);
    assert!(moved(&app, [24., 24.]), "{:?}", app.ui.pan_pt);
    mouse(&mut app, M::ScrollLeft, at, Mods::NONE);
    assert!(moved(&app, [0., 24.]), "{:?}", app.ui.pan_pt);

    // Middle drag pans by the distance dragged.
    let pan = app.ui.pan_pt;
    let s = app.viewport.scale_px_per_pt;
    mouse(&mut app, M::Down(MouseButton::Middle), at, Mods::NONE);
    mouse(
        &mut app,
        M::Drag(MouseButton::Middle),
        [470, 265],
        Mods::NONE,
    );
    mouse(&mut app, M::Up(MouseButton::Middle), [470, 265], Mods::NONE);
    assert!((app.ui.pan_pt[0] - (pan[0] + 10. / s)).abs() < 0.01);
    assert!((app.ui.pan_pt[1] - (pan[1] + 5. / s)).abs() < 0.01);
    assert!(app.manip.drag.is_none());
    Ok(())
}
