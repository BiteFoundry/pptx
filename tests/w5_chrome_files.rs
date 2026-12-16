//! Stage 3A-1 slice 3: ribbon chrome, status pills, popovers, context menus,
//! find and replace, the Files, Review and Audit drawers, comment pins and the
//! speaker notes keys.
use anyhow::Result;
use bitefoundry_pixel_ui::{DrawCtx, PixelSurface, StudioPalette};
use bitefoundry_pptx::{
    CommentAnchor, PptxEdit, ShapeKind, TextBody, TextParagraph, TextRun, TextStyle,
};
use bitefoundry_theme::SemanticStyles;
use bitefoundry_tui_mouse::HitMap;
use pptx_cli::{
    audit::SlideAudit,
    index,
    session::{DeckSession, SaveOptions},
    studio::{
        audit_drawer::{self, QuickFix},
        chrome::{self, MenuTarget},
        geom::TriState,
        input::{self, InputOutcome},
        notes_pane, review_drawer, ActionId, ColorTarget, DrawerKind, EditMode, FocusContext,
        RibbonPopover, RibbonTabId, StudioApp, StudioFrameView, StudioHit,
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
use std::{
    fs,
    time::{Duration, Instant},
};
use tempfile::tempdir;

const AREA: Rect = Rect::new(0, 0, 160, 48);
const CELL: (u16, u16) = (9, 18);

fn render(app: &mut StudioApp, area: Rect) -> Vec<u8> {
    app.render_pixel_rgba(area, CELL).unwrap().2
}

fn find(app: &StudioApp, hit: StudioHit) -> Option<Rect> {
    app.hits.find_rect(|h| *h == hit)
}

fn rect(app: &StudioApp, hit: StudioHit) -> Rect {
    find(app, hit).unwrap_or_else(|| panic!("no hit for {hit:?}"))
}

fn down(r: Rect) -> Event {
    Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: r.x,
        row: r.y,
        modifiers: Mods::NONE,
    })
}

/// Render, then press the left button on `hit` through the global router.
fn click(app: &mut StudioApp, hit: StudioHit) {
    render(app, AREA);
    let r = rect(app, hit);
    input::handle_event(app, down(r), AREA);
}

/// Render, then press the left button on `hit` inside the right drawer.
fn drawer_click(app: &mut StudioApp, hit: StudioHit) {
    render(app, AREA);
    let r = rect(app, hit);
    assert!(
        review_drawer::handle_event(app, &down(r)).is_some(),
        "{hit:?}"
    );
}

fn drawer_key(app: &mut StudioApp, code: KeyCode, mods: Mods) {
    assert!(review_drawer::handle_event(app, &Event::Key(KeyEvent::new(code, mods))).is_some());
}

fn set_query(app: &mut StudioApp, text: &str) {
    app.right_drawer.as_mut().unwrap().query = text.into();
}

fn crop(rgba: &[u8], area: Rect, r: Rect) -> Vec<u8> {
    let stride = usize::from(area.width) * usize::from(CELL.0) * 4;
    let (x0, w) = (
        usize::from(r.x) * usize::from(CELL.0),
        usize::from(r.width) * usize::from(CELL.0),
    );
    let (y0, h) = (
        usize::from(r.y) * usize::from(CELL.1),
        usize::from(r.height) * usize::from(CELL.1),
    );
    (y0..y0 + h)
        .flat_map(|y| rgba[y * stride + x0 * 4..y * stride + (x0 + w) * 4].to_vec())
        .collect()
}

/// Paint with a free-standing pixel context the size of the frame.
fn paint<R>(app: &StudioApp, f: impl FnOnce(&StudioFrameView<'_>, &mut DrawCtx<'_>) -> R) -> R {
    let (w, h) = (
        u32::from(AREA.width) * u32::from(CELL.0),
        u32::from(AREA.height) * u32::from(CELL.1),
    );
    let mut rgba = vec![0; (w * h * 4) as usize];
    let mut surf = PixelSurface::new(&mut rgba, w, h);
    let styles = SemanticStyles::new(bitefoundry_theme::editorial_dark());
    let palette = StudioPalette::from_semantic(&styles, true);
    let (mut fonts, mut swash) = (
        cosmic_text::FontSystem::new(),
        cosmic_text::SwashCache::new(),
    );
    let mut ctx = DrawCtx {
        surf: &mut surf,
        palette: &palette,
        fonts: &mut fonts,
        swash: &mut swash,
    };
    f(&app.frame_view(), &mut ctx)
}

fn plain(body: &TextBody) -> String {
    body.paragraphs
        .iter()
        .map(|p| p.runs.iter().map(|r| r.text.as_str()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn texts(app: &StudioApp) -> Vec<String> {
    let slide = app.current_slide_id().unwrap();
    app.session
        .deck()
        .shapes(slide)
        .unwrap()
        .into_iter()
        .filter_map(|s| match s.kind {
            ShapeKind::Shape { text: Some(b), .. } => Some(plain(&b)),
            _ => None,
        })
        .filter(|t| !t.is_empty())
        .collect()
}

/// A text box holding `text`, committed and left selected.
fn text_box(app: &mut StudioApp, text: &str) -> u32 {
    app.perform_action(ActionId::InsertTextBox);
    input::handle_event(app, Event::Paste(text.into()), AREA);
    app.commit_inline_edit();
    assert!(matches!(app.ui.edit_mode, EditMode::Normal));
    app.ui.selected_shape_id.unwrap()
}

#[test]
fn contextual_tabs_and_keytips_fit_compact_and_wide_frames() -> Result<()> {
    for area in [Rect::new(0, 0, 100, 30), Rect::new(0, 0, 180, 48)] {
        let mut app = StudioApp::blank(false, false)?;
        pptx_cli::studio::popovers::table_grid_insert(&mut app, 3, 3)?;
        app.sync_focus_context();
        assert_eq!(app.ui.focus_context, FocusContext::Table);
        let plain = render(&mut app, area);
        let tabs: Vec<_> = app
            .hits
            .entries()
            .iter()
            .filter_map(|(r, h)| matches!(h, StudioHit::RibbonTab(_)).then_some(*r))
            .collect();
        assert!(tabs.iter().all(|r| r.right() <= area.right()), "{area:?}");
        assert!(tabs.windows(2).all(|w| w[0].right() <= w[1].x), "{area:?}");
        assert!(find(&app, StudioHit::RibbonTab(RibbonTabId::Home)).is_some());
        if area.width >= 180 {
            for &tab in FocusContext::Table.tabs() {
                assert!(find(&app, StudioHit::RibbonTab(tab)).is_some(), "{tab:?}");
            }
        }
        assert!(find(&app, StudioHit::Action(ActionId::ToggleRibbonCollapse)).is_some());
        app.ui.keytips_open = true;
        assert_ne!(plain, render(&mut app, area), "F9 draws keytip badges");
    }
    Ok(())
}

#[test]
fn tristate_buttons_and_titlebar_badges() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let shape_id = text_box(&mut app, "abcd");
    let slide_id = app.current_slide_id().unwrap();
    let body = |bold: [bool; 2]| TextBody {
        paragraphs: vec![TextParagraph {
            runs: bold
                .iter()
                .zip(["ab", "cd"])
                .map(|(b, text)| TextRun {
                    text: text.into(),
                    style: TextStyle {
                        bold: Some(*b),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut crops = vec![];
    for (bold, state) in [
        ([false, false], TriState::Off),
        ([true, true], TriState::On),
        ([true, false], TriState::Mixed),
    ] {
        let text = body(bold);
        app.apply_deck_edits(
            &[PptxEdit::SetText {
                slide_id,
                shape_id,
                text,
            }],
            None,
        )?;
        app.ui.selected_shape_id = Some(shape_id);
        app.manip.selected_ids = std::iter::once(shape_id).collect();
        assert_eq!(app.frame_view().bold_state, state);
        let rgba = render(&mut app, AREA);
        crops.push(crop(
            &rgba,
            AREA,
            rect(&app, StudioHit::Action(ActionId::ToggleBold)),
        ));
    }
    assert_ne!(crops[0], crops[1], "On is a filled pill");
    assert_ne!(crops[1], crops[2], "Mixed differs from On");
    assert_ne!(crops[0], crops[2], "Mixed differs from Off");

    let wide = Rect::new(0, 0, 180, 48);
    let title = Rect::new(0, 0, 180, 1);
    let calm = crop(&render(&mut app, wide), wide, title);
    assert!(find(&app, StudioHit::StatusBadgeReload).is_none());
    app.external_changed = true;
    render(&mut app, wide);
    let reload = rect(&app, StudioHit::StatusBadgeReload);
    assert_eq!(reload.y, 0, "the reload pill sits in the title bar");
    app.external_changed = false;
    app.read_only = true;
    let read_only = crop(&render(&mut app, wide), wide, title);
    assert!(find(&app, StudioHit::StatusBadgeReload).is_none());
    assert_ne!(calm, read_only, "READ-ONLY pill");
    Ok(())
}

#[test]
fn language_and_ime_pills_switch_independently() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    render(&mut app, AREA);
    let lang = rect(&app, StudioHit::StatusLang);
    let ime = rect(&app, StudioHit::Action(ActionId::ToggleIme));
    assert!(lang.intersection(ime).is_empty());
    click(&mut app, StudioHit::Action(ActionId::ToggleIme));
    assert!(app.ui.ime_hangul && !app.ui.ko);
    click(&mut app, StudioHit::StatusLang);
    assert!(app.ui.ime_hangul && app.ui.ko);
    click(&mut app, StudioHit::Action(ActionId::ToggleIme));
    assert!(!app.ui.ime_hangul && app.ui.ko);
    Ok(())
}

#[test]
fn zoom_slider_maps_ends_and_snaps_the_middle() -> Result<()> {
    let r = Rect::new(10, 0, 21, 1);
    assert_eq!(chrome::zoom_from_slider(r, 10), 0.1);
    assert_eq!(chrome::zoom_from_slider(r, 30), 4.0);
    assert_eq!(chrome::zoom_from_slider(r, 20), 1.0);
    assert_eq!(chrome::zoom_from_slider(r, 0), 0.1);
    assert_eq!(chrome::zoom_from_slider(r, 99), 4.0);
    assert!(chrome::zoom_from_slider(r, 15) < 1.0 && chrome::zoom_from_slider(r, 25) > 1.0);
    let mut app = StudioApp::blank(false, false)?;
    render(&mut app, AREA);
    let slider = rect(&app, StudioHit::StatusZoomSlider);
    assert!(app.layout.status.contains(slider.as_position()));
    Ok(())
}

#[test]
fn popover_grids_and_target_context_menus() -> Result<()> {
    use RibbonPopover::*;
    assert_eq!(chrome::popover_columns(ColorPicker(ColorTarget::Text)), 10);
    assert_eq!(chrome::popover_columns(ShapeGallery), 6);
    assert_eq!(
        chrome::popover_columns(TableGridPicker { hover: (0, 0) }),
        8
    );
    assert_eq!(chrome::popover_columns(FontPicker), 1);
    assert!(chrome::color_rows(&[]).iter().all(|row| row.len() == 10));
    assert!(chrome::menu_enabled(true, ActionId::Copy));
    assert!(!chrome::menu_enabled(true, ActionId::DeleteSlide));

    let menu = |slide_index| ContextMenu {
        x: 60,
        y: 20,
        slide_index,
    };
    let mut app = StudioApp::blank(false, false)?;
    let mut cases = vec![
        (menu(Some(0)), MenuTarget::Slide),
        (menu(None), MenuTarget::Canvas),
    ];
    text_box(&mut app, "Menu");
    cases.push((menu(None), MenuTarget::Shape));
    for (popover, target) in cases {
        if target == MenuTarget::Canvas {
            app.ui.selected_shape_id = None;
            app.manip.selected_ids.clear();
        } else if target == MenuTarget::Shape {
            text_box(&mut app, "Menu");
        }
        let total = chrome::context_groups(target).concat();
        for read_only in [false, true] {
            app.read_only = read_only;
            app.ui.active_popover = Some(popover);
            render(&mut app, AREA);
            assert_eq!(chrome::context_target(&app.frame_view()), Some(target));
            let items: Vec<_> = app
                .hits
                .entries()
                .iter()
                .filter_map(|(_, h)| match h {
                    StudioHit::ContextMenuItem(i) => Some(*i),
                    _ => None,
                })
                .collect();
            let enabled: Vec<_> = (0..total.len())
                .filter(|&i| chrome::menu_enabled(read_only, total[i]))
                .collect();
            assert_eq!(items, enabled, "{target:?} read_only={read_only}");
        }
        app.read_only = false;
        app.ui.active_popover = None;
    }
    assert!(chrome::context_groups(MenuTarget::Table)
        .concat()
        .contains(&ActionId::TableInsertRow));
    assert!(chrome::context_groups(MenuTarget::Chart)
        .concat()
        .contains(&ActionId::EditChartData));
    Ok(())
}

#[test]
fn find_and_replace_one_is_a_single_undo_step() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    text_box(&mut app, "foo bar foo");
    let ev = |code, mods| Event::Key(KeyEvent::new(code, mods));
    app.ui.find.open = true;
    app.ui.find.focused = true;
    for c in "foo".chars() {
        assert!(chrome::handle_find_event(&mut app, &ev(Char(c), Mods::NONE)).is_some());
    }
    assert_eq!(app.ui.find.matches.len(), 2);
    chrome::handle_find_event(&mut app, &ev(Char('h'), Mods::CONTROL));
    assert!(app.ui.find.replace_open && app.ui.find.focus_replace);
    for c in "baz".chars() {
        chrome::handle_find_event(&mut app, &ev(Char(c), Mods::NONE));
    }
    assert_eq!(app.ui.find.replace, "baz");
    chrome::handle_find_event(&mut app, &ev(Enter, Mods::NONE));
    assert_eq!(texts(&app), ["baz bar foo"]);
    assert_eq!(
        app.ui.find.matches.len(),
        1,
        "the search runs again and moves on"
    );
    app.perform_action(ActionId::Undo);
    assert_eq!(texts(&app), ["foo bar foo"], "one undo restores the text");
    // Tab returns to the query, Shift+Enter steps back, Esc closes.
    chrome::handle_find_event(&mut app, &ev(Tab, Mods::NONE));
    assert!(!app.ui.find.focus_replace);

    render(&mut app, AREA);
    assert_eq!(app.layout.find_bar.height, 2);
    let hits = paint(&app, |view, ctx| {
        let mut hits = HitMap::new();
        chrome::paint_find_bar(view, ctx, &mut hits);
        hits
    });
    use StudioHit::*;
    for hit in [
        FindInput,
        ReplaceInput,
        FindPrev,
        FindNext,
        FindToggleCase,
        FindToggleWord,
        FindClose,
        FindReplaceOne,
        FindReplaceAll,
    ] {
        let r = hits
            .find_rect(|h| *h == hit)
            .unwrap_or_else(|| panic!("{hit:?}"));
        assert!(app.layout.find_bar.contains(r.as_position()), "{hit:?}");
    }
    app.read_only = true;
    assert!(chrome::find_replace_current(&mut app).is_err());
    assert_eq!(texts(&app), ["foo bar foo"]);
    chrome::handle_find_event(&mut app, &ev(Esc, Mods::NONE));
    assert!(!app.ui.find.open);
    Ok(())
}

#[test]
fn files_drawer_lists_folders_and_decks_and_opens_them() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("sub"))?;
    DeckSession::blank()?.save_as(root.join("b.pptx"), SaveOptions::default())?;
    for name in ["a.PPTM", "notes.txt", ".hidden.pptx", "~$b.pptx"] {
        fs::write(root.join(name), b"x")?;
    }
    let mut app = StudioApp::blank(false, false)?;
    app.ui.files_dir = Some(root.into());
    app.perform_action(ActionId::ToggleFilesDrawer);
    let names = |app: &StudioApp| {
        app.ui
            .files_entries
            .iter()
            .map(|(n, d)| (n.clone(), *d))
            .collect::<Vec<_>>()
    };
    let entry = |n: &str, d| (n.to_string(), d);
    assert_eq!(
        names(&app),
        [
            entry("..", true),
            entry("sub", true),
            entry("a.PPTM", false),
            entry("b.pptx", false)
        ]
    );
    render(&mut app, AREA);
    for hit in [
        StudioHit::FileBrowserUp,
        StudioHit::FileBrowserEntry(1),
        StudioHit::FileBrowserEntry(3),
        StudioHit::Action(ActionId::NewDeck),
    ] {
        assert!(app
            .layout
            .right_drawer
            .contains(rect(&app, hit).as_position()));
    }
    drawer_click(&mut app, StudioHit::FileBrowserEntry(1));
    assert_eq!(app.ui.files_dir, Some(root.join("sub")));
    assert_eq!(names(&app), [entry("..", true)]);
    drawer_click(&mut app, StudioHit::FileBrowserUp);
    assert_eq!(app.ui.files_dir.as_deref(), Some(root));
    // Unsaved edits keep the deck open.
    app.dirty = true;
    drawer_click(&mut app, StudioHit::FileBrowserEntry(3));
    assert!(app.session.path().is_none());
    app.dirty = false;
    drawer_click(&mut app, StudioHit::FileBrowserEntry(3));
    let opened = app.session.path().unwrap().canonicalize()?;
    assert_eq!(opened, root.join("b.pptx").canonicalize()?);
    assert!(app.right_drawer.is_none());
    // The opened deck is recent, and a template starts a new themed deck.
    app.perform_action(ActionId::ToggleFilesDrawer);
    render(&mut app, AREA);
    assert!(find(&app, StudioHit::FileRecent(0)).is_some());
    let new = rect(&app, StudioHit::Action(ActionId::NewDeck));
    let template = app
        .hits
        .entries()
        .iter()
        .find(|(r, h)| r.y == new.y && r.x > new.x && matches!(h, StudioHit::ModalItem(_)))
        .map(|(r, _)| *r)
        .unwrap();
    review_drawer::handle_event(&mut app, &down(template));
    assert!(app.session.path().is_none() && app.dirty && app.session.can_undo());
    Ok(())
}

#[test]
fn read_only_files_drawer_never_creates_the_index() -> Result<()> {
    const TEST: &str = "read_only_files_drawer_never_creates_the_index";
    if std::env::var_os("W5_FILES_INDEX_CHILD").is_none() {
        let dir = tempdir()?;
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", TEST, "--nocapture"])
            .env("W5_FILES_INDEX_CHILD", "1")
            .env("PPTX_DATA_DIR", dir.path())
            .status()?;
        assert!(status.success());
        return Ok(());
    }
    let data = std::env::var_os("PPTX_DATA_DIR").unwrap();
    let db = index::default_db_path();
    let files = tempdir()?;
    DeckSession::blank()?.save_as(files.path().join("deck.pptx"), SaveOptions::default())?;
    let mut app = StudioApp::blank(false, false)?;
    app.read_only = true;
    app.ui.files_dir = Some(files.path().into());
    app.perform_action(ActionId::ToggleFilesDrawer);
    review_drawer::start_indexing(&mut app);
    assert!(!app.ui.files_indexing);
    assert!(!review_drawer::poll_index_result(&mut app));
    render(&mut app, AREA);
    assert!(!db.exists());
    assert_eq!(
        fs::read_dir(&data)?.count(),
        0,
        "nothing under the data dir"
    );
    // A writable session indexes on a worker thread and reports back.
    app.read_only = false;
    review_drawer::start_indexing(&mut app);
    assert!(app.ui.files_indexing);
    let start = Instant::now();
    while !review_drawer::poll_index_result(&mut app) {
        assert!(start.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!app.ui.files_indexing && db.exists());
    let hits = &app.right_drawer.as_ref().unwrap().file_hits;
    assert!(
        hits.iter().any(|label| label.contains("deck.pptx")),
        "{hits:?}"
    );
    Ok(())
}

#[test]
fn review_author_edit_anchor_scope_filter_and_pins() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let shape = text_box(&mut app, "Anchor");
    let first = app.current_slide_id().unwrap();
    app.perform_action(ActionId::ToggleReviewDrawer);
    assert_eq!(app.right_drawer.as_ref().unwrap().kind, DrawerKind::Review);

    drawer_click(&mut app, StudioHit::CommentAuthorEdit);
    assert!(app.ui.editing_comment_id.is_some());
    set_query(&mut app, "Kim");
    drawer_key(&mut app, Enter, Mods::NONE);
    assert_eq!(app.ui.comment_author, "Kim");
    assert!(app.ui.editing_comment_id.is_none());

    set_query(&mut app, "Check this");
    drawer_key(&mut app, Enter, Mods::NONE);
    let c = app.session.deck().comments(first)?.remove(0);
    assert_eq!((c.author.as_str(), c.text.as_str()), ("Kim", "Check this"));
    assert_eq!(c.anchor, CommentAnchor::Shape(shape));

    drawer_click(&mut app, StudioHit::CommentEdit(0));
    assert_eq!(app.right_drawer.as_ref().unwrap().query, "Check this");
    set_query(&mut app, "Checked");
    drawer_key(&mut app, Enter, Mods::NONE);
    assert_eq!(app.session.deck().comments(first)?[0].text, "Checked");
    assert_eq!(app.session.deck().comments(first)?.len(), 1);
    // Esc leaves an edit without closing the drawer.
    drawer_click(&mut app, StudioHit::CommentEdit(0));
    drawer_key(&mut app, Esc, Mods::NONE);
    assert!(app.ui.editing_comment_id.is_none() && app.right_drawer.is_some());

    app.ui.selected_shape_id = None;
    app.manip.selected_ids.clear();
    drawer_click(&mut app, StudioHit::ModalItem(0));
    assert!(
        app.manip.selected_ids.contains(&shape),
        "the anchor is selected"
    );

    render(&mut app, AREA);
    let pins = paint(&app, |view, ctx| {
        let mut hits = HitMap::new();
        review_drawer::paint_comment_pins(view, ctx, &mut hits);
        hits
    });
    let pin = pins
        .find_rect(|h| *h == StudioHit::CanvasCommentPin(0))
        .unwrap();
    assert!(app.layout.canvas.contains(pin.as_position()));

    app.perform_action(ActionId::NewSlide);
    let second = app.current_slide_id().unwrap();
    assert_ne!(first, second);
    app.ui.selected_shape_id = None;
    app.manip.selected_ids.clear();
    set_query(&mut app, "Second");
    drawer_key(&mut app, Enter, Mods::NONE);
    assert_eq!(
        app.session.deck().comments(second)?[0].anchor,
        CommentAnchor::Slide
    );
    app.select_slide(first);
    drawer_click(&mut app, StudioHit::CommentScopeToggle);
    assert!(app.ui.comment_deck_wide);
    let rows = |app: &StudioApp| {
        review_drawer::comment_rows(app.session.deck(), &app.ui, app.current_slide_index())
            .unwrap()
            .len()
    };
    assert_eq!(rows(&app), 2);
    drawer_click(&mut app, StudioHit::ModalItem(1));
    assert_eq!(
        app.current_slide_id(),
        Some(second),
        "a deck-wide row jumps"
    );
    drawer_key(&mut app, Enter, Mods::CONTROL);
    assert_eq!(app.session.deck().comments(second)?[0].resolved, Some(true));
    drawer_click(&mut app, StudioHit::CommentFilterToggle);
    assert!(app.ui.comment_filter_unresolved);
    assert_eq!(rows(&app), 1);
    // Read-only sessions cannot start an edit.
    app.read_only = true;
    render(&mut app, AREA);
    assert!(find(&app, StudioHit::CommentEdit(0)).is_none());
    Ok(())
}

#[test]
fn audit_quick_fixes_follow_the_finding_and_read_only() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    text_box(&mut app, "Dear {{name}}");
    let report = SlideAudit::run(app.session.deck())?;
    assert!(!report.checks_run.is_empty() && !report.fidelity_checks_run.is_empty());
    let index = |check: &str| {
        report
            .findings
            .iter()
            .position(|f| f.check == check)
            .unwrap_or_else(|| panic!("{check}"))
    };
    let (token, notes) = (index("unreplaced_token"), index("missing_notes"));
    app.perform_action(ActionId::ToggleAuditDrawer);
    render(&mut app, AREA);
    assert!(find(&app, StudioHit::AuditQuickFix(token)).is_some());
    assert!(find(&app, StudioHit::AuditQuickFix(notes)).is_some());
    // The fix button leaves the start of its row to the finding itself.
    let row = rect(&app, StudioHit::ModalItem(notes));
    assert_eq!(
        app.hits.hit(row.x, row.y),
        Some(StudioHit::ModalItem(notes))
    );

    app.read_only = true;
    render(&mut app, AREA);
    assert!(find(&app, StudioHit::AuditQuickFix(notes)).is_none());
    assert!(audit_drawer::apply_quick_fix(&mut app, notes).is_err());
    drawer_click(&mut app, StudioHit::AuditQuickFix(token));
    assert!(app.ui.find.open);
    assert_eq!(app.ui.find.query, "{{name}}");
    assert_eq!(app.ui.find.matches.len(), 1);

    app.read_only = false;
    app.ui.find.open = false;
    audit_drawer::apply_quick_fix(&mut app, notes)?;
    assert!(matches!(
        app.ui.edit_mode,
        EditMode::InlineText { is_notes: true, .. }
    ));
    assert_eq!(
        QuickFix::for_check("empty_slide"),
        Some(QuickFix::EditTitle)
    );
    assert_eq!(QuickFix::for_check("low_contrast"), None);
    assert!(!QuickFix::FindToken.mutates() && QuickFix::AltText.mutates());
    Ok(())
}

#[test]
fn notes_keys_copy_cut_paste_and_commit() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let slide = app.current_slide_id().unwrap();
    app.perform_action(ActionId::EditNotes);
    assert!(matches!(
        app.ui.edit_mode,
        EditMode::InlineText { is_notes: true, .. }
    ));
    let key = |app: &mut StudioApp, code, mods| {
        notes_pane::handle_notes_key(app, KeyEvent::new(code, mods))
    };
    app.draft = "alpha\nbeta".into();
    app.editor.caret = 2;
    assert!(key(&mut app, Char('c'), Mods::CONTROL).is_some());
    assert_eq!(app.draft, "alpha\nbeta", "copy leaves the draft");
    app.editor.caret = app.draft.len();
    key(&mut app, Char('v'), Mods::CONTROL);
    assert_eq!(app.draft, "alpha\nbetaalpha\n");
    app.editor.caret = 0;
    key(&mut app, Char('x'), Mods::CONTROL);
    assert_eq!(app.draft, "betaalpha\n", "cut takes the caret's line");
    key(&mut app, Char('a'), Mods::CONTROL);
    assert!(notes_pane::notes_all_selected(&app.draft));
    key(&mut app, Char('x'), Mods::CONTROL);
    assert!(app.draft.is_empty());
    key(&mut app, Char('v'), Mods::CONTROL);
    assert_eq!(app.draft, "betaalpha\n");
    key(&mut app, Enter, Mods::NONE);
    assert_eq!(app.draft, "betaalpha\n\n", "Enter starts a new line");
    assert!(
        key(&mut app, Char('q'), Mods::NONE).is_none(),
        "typing passes on"
    );
    app.draft = "Speaker line".into();
    app.editor.caret = app.draft.len();
    assert_eq!(
        key(&mut app, Enter, Mods::CONTROL),
        Some(InputOutcome::Base)
    );
    assert!(matches!(app.ui.edit_mode, EditMode::Normal));
    let notes = app.session.deck().notes(slide)?.unwrap();
    assert_eq!(plain(&notes.body), "Speaker line");
    assert_eq!(
        notes_pane::notes_counts("a bc\nd", false),
        "5 chars · 3 words"
    );
    assert_eq!(notes_pane::notes_counts("가 나", true), "3자 · 2단어");
    Ok(())
}
