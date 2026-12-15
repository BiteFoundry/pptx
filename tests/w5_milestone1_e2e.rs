//! Stage 3A-2 Milestone 1: the cross-slice hooks wired end to end, driven
//! through the same input router and painters as the running Studio.
use anyhow::Result;
use bitefoundry_pptx::{CommentAnchor, PptxEdit, ShapeGeom, ShapeKind, Transform2D};
use pptx_cli::{
    audit::SlideAudit,
    export::PdfLayout,
    session::{DeckSession, SaveOptions},
    studio::{
        audit_drawer,
        clipboard::{MemoryClipboard, PasteMode, StudioClipboard},
        dialogs::DialogKind,
        input::handle_event,
        popovers, ActionId, DrawerKind, EditMode, FormatPainterMode, RibbonPopover, StudioApp,
        StudioHit,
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
use std::fs;
use tempfile::tempdir;

const AREA: Rect = Rect::new(0, 0, 160, 48);
const CELL: (u16, u16) = (9, 18);
const LEFT: MouseButton = MouseButton::Left;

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

fn frame(app: &mut StudioApp) {
    app.render_pixel_rgba(AREA, CELL).unwrap();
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

fn press(app: &mut StudioApp, hit: StudioHit) {
    let r = find(app, hit).unwrap_or_else(|| panic!("no hit for {hit:?}"));
    assert_eq!(app.hits.hit(r.x, r.y), Some(hit));
    mouse(app, MouseEventKind::Down(LEFT), (r.x, r.y), Mods::NONE);
    mouse(app, MouseEventKind::Up(LEFT), (r.x, r.y), Mods::NONE);
}

fn text_box(app: &mut StudioApp, text: &str) -> u32 {
    app.perform_action(ActionId::InsertTextBox);
    paste(app, text);
    key(app, Enter, Mods::CONTROL);
    app.ui.selected_shape_id.unwrap()
}

/// (text, bold, italic, underline) of one run.
type Run = (String, Option<bool>, Option<bool>, Option<String>);

/// Each run of the shape's first paragraph.
fn runs(app: &StudioApp, id: u32) -> Vec<Run> {
    let shapes = app.session.deck().shapes(app.ui.selected_slide_id).unwrap();
    let shape = shapes.iter().find(|s| s.id == id).unwrap();
    let ShapeKind::Shape {
        text: Some(body), ..
    } = &shape.kind
    else {
        panic!("{id} has no text")
    };
    let r = &body.paragraphs[0].runs;
    r.iter()
        .map(|r| {
            let s = &r.style;
            (r.text.clone(), s.bold, s.italic, s.underline.clone())
        })
        .collect()
}

/// The terminal cell over the middle of a slide frame, after a frame.
fn center_cell(app: &StudioApp, x: &Transform2D) -> (u16, u16) {
    let pt = |emu: i64| emu as f32 / 12700.;
    let mid = [pt(x.off_x + x.ext_cx / 2), pt(x.off_y + x.ext_cy / 2)];
    let [px, py] = app.viewport.pt_to_px(mid);
    let (w, h) = app.ui.last_cell_px;
    ((px / w as f32) as u16, (py / h as f32) as u16)
}

fn texts(app: &StudioApp) -> Vec<String> {
    let deck = app.session.deck();
    let shapes = deck.shapes(app.current_slide_id().unwrap()).unwrap();
    shapes
        .iter()
        .filter_map(|s| match &s.kind {
            ShapeKind::Shape {
                text: Some(body), ..
            } => Some(
                body.paragraphs
                    .iter()
                    .flat_map(|p| &p.runs)
                    .map(|r| r.text.as_str())
                    .collect(),
            ),
            _ => None,
        })
        .collect()
}

fn table(app: &StudioApp, id: u32) -> bitefoundry_pptx::TableData {
    let tables = app.session.deck().tables(app.ui.selected_slide_id).unwrap();
    tables.into_iter().find(|t| t.0 == id).unwrap().1
}

fn add_picture(app: &mut StudioApp, alt: Option<&str>) -> Result<u32> {
    let mut pixels = tiny_skia::Pixmap::new(8, 8).unwrap();
    pixels.fill(tiny_skia::Color::from_rgba8(30, 90, 200, 255));
    let edit = PptxEdit::AddPicture {
        slide_id: app.ui.selected_slide_id,
        bytes: pixels.encode_png()?,
        xfrm: Transform2D {
            off_x: 1_000_000,
            off_y: 1_000_000,
            ext_cx: 1_000_000,
            ext_cy: 1_000_000,
            ..Default::default()
        },
        alt_desc: alt.map(Into::into),
        svg_bytes: None,
        alt_title: None,
        crop: None,
        effects: Default::default(),
    };
    app.apply_deck_edits(&[edit], None)?;
    Ok(app
        .session
        .deck()
        .shapes(app.ui.selected_slide_id)?
        .last()
        .unwrap()
        .id)
}

#[test]
fn s01_ribbon_and_mini_toolbar_bold_keep_the_draft_and_selection() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let id = text_box(&mut app, "Hello world");
    key(&mut app, F(2), Mods::NONE);
    key(&mut app, Char('a'), Mods::CONTROL);
    frame(&mut app);
    let selection = app.manip.text_draft.as_ref().unwrap().selection;
    assert!(selection.is_some_and(|(a, b)| a != b));
    press(&mut app, StudioHit::Action(ActionId::ToggleBold));
    frame(&mut app);
    assert!(app.toasts.is_empty(), "{:?}", app.toasts.current());
    assert!(matches!(app.ui.edit_mode, EditMode::InlineText { .. }));
    assert_eq!(app.manip.text_draft.as_ref().unwrap().selection, selection);
    press(
        &mut app,
        StudioHit::MiniToolbarAction(ActionId::ToggleItalic),
    );
    assert_eq!(app.manip.text_draft.as_ref().unwrap().selection, selection);
    assert_eq!(app.ui.selected_shape_id, Some(id));
    key(&mut app, Enter, Mods::CONTROL);
    let r = runs(&app, id);
    assert_eq!(
        (r[0].0.as_str(), r[0].1, r[0].2),
        ("Hello world", Some(true), Some(true))
    );
    Ok(())
}

#[test]
fn s02_esc_cancels_and_ctrl_enter_commits_underline() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let id = text_box(&mut app, "Base");
    let (epoch, undo) = (app.deck_epoch, app.session.can_undo());
    key(&mut app, F(2), Mods::NONE);
    paste(&mut app, " draft");
    key(&mut app, Esc, Mods::NONE);
    assert!(matches!(app.ui.edit_mode, EditMode::Normal));
    assert_eq!((app.deck_epoch, app.session.can_undo()), (epoch, undo));
    assert_eq!(runs(&app, id)[0].0, "Base");
    key(&mut app, F(2), Mods::NONE);
    key(&mut app, Char('a'), Mods::CONTROL);
    key(&mut app, Char('u'), Mods::CONTROL);
    key(&mut app, Enter, Mods::CONTROL);
    assert!(app.deck_epoch > epoch);
    assert_eq!(runs(&app, id)[0].3.as_deref(), Some("sng"));
    Ok(())
}

#[test]
fn s03_f8_switches_language_and_shift_space_only_the_ime() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let before = (app.ui.ko, app.ui.ime_hangul, app.editor.hangul);
    key(&mut app, F(8), Mods::NONE);
    assert_eq!(
        (app.ui.ko, app.ui.ime_hangul, app.editor.hangul),
        (!before.0, before.1, before.2)
    );
    key(&mut app, Char(' '), Mods::SHIFT);
    assert_eq!((app.ui.ko, app.ui.ime_hangul), (!before.0, !before.1));
    assert_eq!(app.editor.hangul, app.ui.ime_hangul);
    Ok(())
}

#[test]
fn s04_f5_commits_the_draft_first_and_stops_when_it_cannot() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    app.perform_action(ActionId::InsertTextBox);
    let id = app.ui.selected_shape_id.unwrap();
    paste(&mut app, "Show");
    key(&mut app, F(5), Mods::NONE);
    assert!(app.ui.slideshow.is_some());
    assert!(app.manip.text_draft.is_none());
    key(&mut app, Esc, Mods::NONE);
    assert!(app.ui.slideshow.is_none());
    assert_eq!(runs(&app, id)[0].0, "Show");
    // Another document under the open editor: the commit fails, nothing plays.
    app.perform_action(ActionId::InsertTextBox);
    paste(&mut app, "Lost");
    app.session = DeckSession::blank()?;
    key(&mut app, F(5), Mods::NONE);
    assert!(app.ui.slideshow.is_none());
    assert!(app.manip.text_draft.is_some());
    assert!(!app.toasts.is_empty());
    Ok(())
}

#[test]
fn s05_read_only_files_drawer_and_f5_create_no_index() -> Result<()> {
    const TEST: &str = "s05_read_only_files_drawer_and_f5_create_no_index";
    if std::env::var_os("W5_M1_INDEX_CHILD").is_none() {
        let dir = tempdir()?;
        let out = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", TEST, "--nocapture"])
            .env("W5_M1_INDEX_CHILD", "1")
            .env("PPTX_DATA_DIR", dir.path())
            .output()?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "{stdout}"
        );
        assert_eq!(fs::read_dir(dir.path())?.count(), 0);
        return Ok(());
    }
    let data = std::env::var_os("PPTX_DATA_DIR").unwrap();
    let files = tempdir()?;
    DeckSession::blank()?.save_as(files.path().join("deck.pptx"), SaveOptions::default())?;
    let mut app = StudioApp::blank(false, false)?;
    app.read_only = true;
    app.ui.files_dir = Some(files.path().into());
    app.perform_action(ActionId::ToggleFilesDrawer);
    frame(&mut app);
    let drawer = app.layout.right_drawer;
    let inside = (drawer.x + drawer.width / 2, drawer.bottom() - 2);
    mouse(&mut app, MouseEventKind::Down(LEFT), inside, Mods::NONE);
    mouse(&mut app, MouseEventKind::Up(LEFT), inside, Mods::NONE);
    key(&mut app, F(5), Mods::NONE);
    assert!(app.ui.slideshow.is_none(), "F5 in the Files drawer indexes");
    assert!(!app.ui.files_indexing);
    frame(&mut app);
    assert!(!pptx_cli::index::default_db_path().exists());
    assert_eq!(
        fs::read_dir(&data)?.count(),
        0,
        "nothing under the data dir"
    );
    Ok(())
}

#[test]
fn s06_ctrl_scroll_zooms_and_the_slider_middle_is_100_percent() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    frame(&mut app);
    let c = app.layout.canvas;
    let at = (c.x + c.width / 2, c.y + c.height / 2);
    let zoom = app.ui.zoom;
    mouse(&mut app, MouseEventKind::ScrollUp, at, Mods::CONTROL);
    assert!(!app.ui.zoom_fit && app.ui.zoom > zoom, "{}", app.ui.zoom);
    assert_eq!(app.current_slide_index(), 0);
    frame(&mut app);
    let slider = find(&app, StudioHit::StatusZoomSlider).unwrap();
    let mid = (slider.x + slider.width / 2, slider.y);
    mouse(&mut app, MouseEventKind::Down(LEFT), mid, Mods::NONE);
    assert!((app.ui.zoom - 1.).abs() < 0.05, "{}", app.ui.zoom);
    // Dragging keeps following the pointer until release.
    let end = (slider.right() - 1, slider.y);
    mouse(&mut app, MouseEventKind::Drag(LEFT), end, Mods::NONE);
    assert!(app.ui.zoom > 3.5, "{}", app.ui.zoom);
    mouse(&mut app, MouseEventKind::Up(LEFT), end, Mods::NONE);
    mouse(&mut app, MouseEventKind::Drag(LEFT), mid, Mods::NONE);
    assert!(app.ui.zoom > 3.5);
    Ok(())
}

#[test]
fn s07_replace_one_then_replace_all() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let id = text_box(&mut app, "cat and cat and cat");
    key(&mut app, Char('h'), Mods::CONTROL);
    paste(&mut app, "cat");
    key(&mut app, Tab, Mods::NONE);
    paste(&mut app, "dog");
    frame(&mut app);
    assert_eq!(app.ui.find.matches.len(), 3);
    press(&mut app, StudioHit::FindReplaceOne);
    assert_eq!(runs(&app, id)[0].0, "dog and cat and cat");
    frame(&mut app);
    press(&mut app, StudioHit::FindReplaceAll);
    assert_eq!(runs(&app, id)[0].0, "dog and dog and dog");
    Ok(())
}

#[test]
fn s08_gallery_grid_styles_paste_special_and_recent_colors() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    // Shape gallery: every preset is a clickable tile.
    app.perform_action(ActionId::ShapeGallery);
    frame(&mut app);
    let tiles = (0..popovers::SHAPE_GALLERY.len())
        .filter(|&i| find(&app, StudioHit::PopoverItem(i)).is_some())
        .count();
    assert!(tiles >= 40, "{tiles}");
    press(&mut app, StudioHit::PopoverItem(3));
    let id = app.ui.selected_shape_id.unwrap();
    let shapes = app.session.deck().shapes(app.ui.selected_slide_id)?;
    let shape = shapes.iter().find(|s| s.id == id).unwrap();
    assert!(
        matches!(&shape.kind, ShapeKind::Shape { geom: Some(ShapeGeom::Preset { name, .. }), .. }
        if name == popovers::SHAPE_GALLERY[3].preset)
    );
    // Arrow keys move by the gallery's columns and Enter inserts.
    app.perform_action(ActionId::ShapeGallery);
    key(&mut app, Down, Mods::NONE);
    assert_eq!(app.ui.popover_selected, app.ui.popover_cols);
    key(&mut app, Enter, Mods::NONE);
    assert!(app.ui.active_popover.is_none() && app.ui.selected_shape_id != Some(id));

    // Shape fill colors land in the recent colors.
    app.perform_action(ActionId::ShapeFill);
    frame(&mut app);
    press(&mut app, StudioHit::PopoverItem(12));
    let recent = app.ui.recent_colors.clone();
    assert_eq!(recent.len(), 1);

    // Table grid and table styles.
    app.perform_action(ActionId::InsertTableGrid);
    assert_eq!(
        app.ui.active_popover,
        Some(RibbonPopover::TableGridPicker { hover: (0, 0) })
    );
    frame(&mut app);
    press(&mut app, StudioHit::TableGridCell(1, 2));
    let grid = app.ui.selected_shape_id.unwrap();
    let t = table(&app, grid);
    assert_eq!((t.rows.len(), t.cols_emu.len()), (2, 3));
    let styles = popovers::table_style_presets();
    assert_eq!(styles.len(), 17);
    for i in [0, 16] {
        app.perform_action(ActionId::TableStyleGallery);
        frame(&mut app);
        for j in 0..styles.len() {
            assert!(find(&app, StudioHit::PopoverItem(j)).is_some(), "style {j}");
        }
        press(&mut app, StudioHit::PopoverItem(i));
        assert_eq!(table(&app, grid).style_id.as_deref(), Some(styles[i].0));
    }

    // Paste special: three clickable modes, none under --read-only.
    app.perform_action(ActionId::PasteSpecial);
    assert_eq!(app.ui.active_popover, Some(RibbonPopover::PasteSpecialMenu));
    frame(&mut app);
    for i in 0..3 {
        assert!(find(&app, StudioHit::PopoverItem(i)).is_some());
    }
    app.read_only = true;
    frame(&mut app);
    assert!(find(&app, StudioHit::PopoverItem(0)).is_none());
    assert!(popovers::paste_special(&mut app, 1).is_err());
    app.read_only = false;
    app.ui.active_popover = None;
    let mut clip = StudioClipboard::new(MemoryClipboard::default());
    let source = text_box(&mut app, "Pasted");
    clip.perform_action(&mut app, ActionId::Copy)?;
    let count = |app: &StudioApp| {
        app.session
            .deck()
            .shapes(app.ui.selected_slide_id)
            .unwrap()
            .len()
    };
    for mode in [PasteMode::KeepSource, PasteMode::PlainText] {
        let before = count(&app);
        clip.paste_special(&mut app, mode)?;
        assert_eq!(count(&app), before + 1, "{mode:?}");
    }
    assert!(clip.paste_special(&mut app, PasteMode::Picture).is_err());
    let mut pixels = tiny_skia::Pixmap::new(4, 4).unwrap();
    pixels.fill(tiny_skia::Color::from_rgba8(10, 200, 30, 255));
    let mut io = MemoryClipboard::default();
    io.image = Some(pixels);
    clip = StudioClipboard::new(io);
    let before = count(&app);
    clip.paste_special(&mut app, PasteMode::Picture)?;
    assert_eq!(count(&app), before + 1);
    assert_ne!(app.ui.selected_shape_id, Some(source));
    Ok(())
}

#[test]
fn s09_text_ui_export_offers_every_layout_and_format() -> Result<()> {
    let tmp = tempdir()?;
    let mut app = StudioApp::blank(false, true)?;
    app.perform_action(ActionId::ExportPdf);
    let EditMode::Export(state) = &mut app.ui.edit_mode else {
        panic!("no export dialog")
    };
    state.layout = PdfLayout::Handout3;
    let text = text_frame(&mut app);
    assert!(text.contains("3-up") && text.contains("HTML") && text.contains("SVG"));
    for (tabs, name) in [(4, "deck.html"), (1, "deck.svg")] {
        for _ in 0..tabs {
            key(&mut app, Tab, Mods::NONE);
        }
        let path = tmp.path().join(name);
        paste(&mut app, &path.display().to_string());
        text_frame(&mut app);
        key(&mut app, Enter, Mods::NONE);
        text_frame(&mut app);
        let written = fs::read_dir(tmp.path())?
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains(&name[5..]));
        assert!(written, "{name}: {:?}", app.toasts.current());
        if !matches!(app.ui.edit_mode, EditMode::Export(_)) {
            app.perform_action(ActionId::ExportPdf);
        }
    }
    Ok(())
}

#[test]
fn s10_comment_pin_opens_review_and_picture_alt_fix_opens_the_dialog() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let slide_id = app.ui.selected_slide_id;
    for text in ["First", "Second"] {
        let edit = PptxEdit::AddComment {
            slide_id,
            author: "Kim".into(),
            text: text.into(),
            anchor: CommentAnchor::Slide,
        };
        app.apply_deck_edits(&[edit], None)?;
    }
    frame(&mut app);
    press(&mut app, StudioHit::CanvasCommentPin(1));
    let drawer = app.right_drawer.as_ref().unwrap();
    assert_eq!((drawer.kind, drawer.selected), (DrawerKind::Review, 1));

    add_picture(&mut app, None)?;
    let report = SlideAudit::run(app.session.deck())?;
    let index = report
        .findings
        .iter()
        .position(|f| f.check == "missing_alt")
        .unwrap();
    audit_drawer::apply_quick_fix(&mut app, index)?;
    assert!(
        matches!(&app.ui.edit_mode, EditMode::Dialog(d) if d.kind == DialogKind::PictureDialog)
    );
    Ok(())
}

#[test]
fn s11_painter_frame_and_table_layout_commands_all_run() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let slide_id = app.ui.selected_slide_id;
    let target = text_box(&mut app, "Target");
    let xfrm = Transform2D {
        off_x: 600_000,
        off_y: 3_800_000,
        ext_cx: 3_000_000,
        ext_cy: 700_000,
        ..Default::default()
    };
    let edit = PptxEdit::MoveResizeRotateShape {
        slide_id,
        shape_id: target,
        xfrm,
    };
    app.apply_deck_edits(&[edit], None)?;
    let brush = text_box(&mut app, "Brush");
    key(&mut app, F(2), Mods::NONE);
    key(&mut app, Char('a'), Mods::CONTROL);
    key(&mut app, Char('b'), Mods::CONTROL);
    key(&mut app, Enter, Mods::CONTROL);
    assert_eq!(runs(&app, brush)[0].1, Some(true));
    assert_ne!(runs(&app, target)[0].1, Some(true));
    // One click copies the format and paints it once.
    frame(&mut app);
    press(&mut app, StudioHit::Action(ActionId::FormatPainter));
    assert_eq!(app.ui.format_painter, FormatPainterMode::Single);
    let at = center_cell(&app, &xfrm);
    mouse(&mut app, MouseEventKind::Down(LEFT), at, Mods::NONE);
    mouse(&mut app, MouseEventKind::Up(LEFT), at, Mods::NONE);
    assert_eq!(runs(&app, target)[0].1, Some(true));
    assert_eq!(app.ui.format_painter, FormatPainterMode::Off);
    // A double click locks the brush until Esc.
    app.ui.selected_shape_id = Some(brush);
    app.manip.selected_ids = [brush].into();
    frame(&mut app);
    press(&mut app, StudioHit::Action(ActionId::FormatPainter));
    press(&mut app, StudioHit::Action(ActionId::FormatPainter));
    assert_eq!(app.ui.format_painter, FormatPainterMode::Locked);
    mouse(&mut app, MouseEventKind::Down(LEFT), at, Mods::NONE);
    mouse(&mut app, MouseEventKind::Up(LEFT), at, Mods::NONE);
    assert_eq!(app.ui.format_painter, FormatPainterMode::Locked);
    key(&mut app, Esc, Mods::NONE);
    assert_eq!(app.ui.format_painter, FormatPainterMode::Off);
    app.ui.selected_shape_id = Some(brush);
    app.manip.selected_ids = [brush].into();
    for action in [ActionId::FlipH, ActionId::Rotate90Cw, ActionId::ToggleLock] {
        app.perform_action(action);
        assert!(
            app.toasts.is_empty(),
            "{action:?}: {:?}",
            app.toasts.current()
        );
    }

    popovers::table_grid_insert(&mut app, 3, 3)?;
    let id = app.ui.selected_shape_id.unwrap();
    app.ui.table_cell = Some((id, 0, 0));
    app.perform_action(ActionId::TableInsertRow);
    app.perform_action(ActionId::TableInsertCol);
    let t = table(&app, id);
    assert_eq!((t.rows.len(), t.cols_emu.len()), (4, 4));
    app.ui.table_selection = Some((id, (0, 0), (1, 1)));
    app.perform_action(ActionId::TableMergeCells);
    let t = table(&app, id);
    assert_eq!(
        (t.rows[0].cells[0].grid_span, t.rows[0].cells[0].row_span),
        (2, 2)
    );
    app.ui.table_cell = Some((id, 0, 0));
    app.perform_action(ActionId::TableUnmergeCells);
    app.perform_action(ActionId::TableDeleteRow);
    app.perform_action(ActionId::TableDeleteCol);
    let t = table(&app, id);
    assert_eq!((t.rows.len(), t.cols_emu.len()), (3, 3));
    assert!(app.toasts.is_empty(), "{:?}", app.toasts.current());
    Ok(())
}

#[test]
fn s12_the_clipboard_outlives_new_and_open_deck() -> Result<()> {
    let tmp = tempdir()?;
    let other = tmp.path().join("other.pptx");
    DeckSession::blank()?.save_as(&other, SaveOptions::default())?;
    let mut clip = StudioClipboard::new(MemoryClipboard::default());
    let mut app = StudioApp::blank(false, false)?;
    text_box(&mut app, "Carry me");
    clip.perform_action(&mut app, ActionId::Copy)?;
    app.perform_action(ActionId::NewDeck);
    // Discard unsaved changes? Yes.
    assert!(matches!(app.ui.edit_mode, EditMode::Confirm(_)));
    key(&mut app, Enter, Mods::NONE);
    assert!(!texts(&app).iter().any(|t| t == "Carry me"));
    clip.perform_action(&mut app, ActionId::Paste)?;
    assert!(texts(&app).iter().any(|t| t == "Carry me"));
    app.perform_action(ActionId::OpenDeck);
    key(&mut app, Enter, Mods::NONE);
    assert!(matches!(app.ui.edit_mode, EditMode::OpenPath));
    paste(&mut app, &other.display().to_string());
    key(&mut app, Enter, Mods::NONE);
    let opened = app.session.path().map(fs::canonicalize).transpose()?;
    assert_eq!(opened, Some(fs::canonicalize(&other)?));
    clip.perform_action(&mut app, ActionId::Paste)?;
    assert!(texts(&app).iter().any(|t| t == "Carry me"));
    Ok(())
}
