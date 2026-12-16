//! Stage 3A-0 contracts: save consent, reload, read-only indexing, IME and
//! language keys, commit-then-play, focus context, shortcuts and dialogs.
use anyhow::Result;
use bitefoundry_pixel_ui::{DrawCtx, PixelSurface, StudioPalette};
use bitefoundry_pptx::{PptxDeck, PptxEdit, WorkingParts};
use bitefoundry_theme::SemanticStyles;
use bitefoundry_tui_chrome::Editor;
use bitefoundry_tui_mouse::HitMap;
use pptx_cli::{
    ops::OpsError,
    session::{DeckSession, SaveOptions},
    studio::{
        dialogs::*,
        geom::{FormatPainterMode, TriState},
        input::handle_event,
        ActionId, EditMode, FocusContext, RibbonPopover, RibbonTabId, StudioApp, StudioHit,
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
use std::{fs, path::Path};
use tempfile::tempdir;

const AREA: Rect = Rect::new(0, 0, 160, 48);
const CELL: (u16, u16) = (9, 18);

fn key(app: &mut StudioApp, code: KeyCode, mods: Mods) {
    handle_event(app, Event::Key(KeyEvent::new(code, mods)), AREA);
}

fn conflict(r: pptx_cli::ops::Result<()>) -> bool {
    matches!(r, Err(OpsError::Conflict(m)) if m == "output already exists")
}

fn signed_deck(path: &Path) -> Result<()> {
    let deck = PptxDeck::blank()?;
    let mut w = WorkingParts::new(deck.package());
    let origin = "_xmlsignatures/origin.sigs";
    let rel =
        "http://schemas.openxmlformats.org/package/2006/relationships/digital-signature/origin";
    w.ensure_rel("", rel, origin, false)?;
    w.stage(origin, vec![]);
    let ct = "application/vnd.openxmlformats-package.digital-signature-origin";
    w.ensure_ct_override(origin, ct)?;
    fs::write(
        path,
        deck.save_patched_to_bytes(&w.into_patch_and_replay(false)?.0)?,
    )?;
    Ok(())
}

#[test]
fn overwrite_consent_names_one_path_and_never_a_signed_original() -> Result<()> {
    let d = tempdir()?;
    let [a, b, c] = ["a", "b", "c"].map(|n| d.path().join(format!("{n}.pptx")));
    let consent = |p: &Path| SaveOptions {
        allow_overwrite_target: Some(p.to_path_buf()),
        strip_signatures: true,
        ..Default::default()
    };
    let mut s = DeckSession::blank()?;
    s.save_as(&a, SaveOptions::default())?;
    fs::write(&b, b"keep")?;
    assert!(conflict(s.save_as(&b, SaveOptions::default())));
    assert!(conflict(s.save_as(&b, consent(&c))));
    assert_eq!(fs::read(&b)?, b"keep");
    s.save_as(&b, consent(&b))?;
    assert!(PptxDeck::open(&b).is_ok());
    let signed = d.path().join("signed.pptx");
    signed_deck(&signed)?;
    let before = fs::read(&signed)?;
    let mut s = DeckSession::open(&signed)?;
    assert!(s.is_signed());
    assert!(matches!(
        s.save_as(&signed, consent(&signed)),
        Err(OpsError::Forbidden(_))
    ));
    assert_eq!(fs::read(&signed)?, before);
    Ok(())
}

#[test]
fn undo_and_redo_labels_follow_history() -> Result<()> {
    let mut s = DeckSession::blank()?;
    let hide = |hidden| {
        [PptxEdit::SetSlideHidden {
            slide_id: 256,
            hidden,
        }]
    };
    s.apply_edits_labeled(&hide(true), &Default::default(), Some("Hide slide"))?;
    assert_eq!((s.undo_label(), s.redo_label()), (Some("Hide slide"), None));
    assert!(s.undo()?);
    assert_eq!((s.undo_label(), s.redo_label()), (None, Some("Hide slide")));
    assert!(s.redo()?);
    s.apply_edits(&hide(false), &Default::default())?;
    assert_eq!((s.undo_label(), s.redo_label()), (None, None));
    assert!(s.undo()?);
    assert_eq!(s.undo_label(), Some("Hide slide"));
    Ok(())
}

#[test]
fn f10_reloads_from_disk_after_asking_about_edits() -> Result<()> {
    let d = tempdir()?;
    let path = d.path().join("r.pptx");
    DeckSession::blank()?.save_as(&path, SaveOptions::default())?;
    let mut app = StudioApp::new(DeckSession::open(&path)?, false, false);
    app.perform_action(ActionId::NewSlide);
    let epoch = app.deck_epoch;
    key(&mut app, F(10), Mods::NONE);
    assert_eq!(
        app.session.deck().slides().len(),
        2,
        "a dirty deck asks first"
    );
    app.confirm_action(true);
    assert_eq!(app.session.deck().slides().len(), 1);
    assert!(!app.dirty && !app.external_changed && app.deck_epoch > epoch);
    assert!(!app.session.can_undo());
    // A clean deck reloads at once and shows a change saved elsewhere.
    let mut other = DeckSession::open(&path)?;
    let layout_part = other.deck().slides()[0].layout_part.clone().unwrap();
    other.apply_edits(
        &[PptxEdit::AddSlide {
            index: 1,
            layout_part,
        }],
        &Default::default(),
    )?;
    other.save(SaveOptions::default())?;
    key(&mut app, F(10), Mods::NONE);
    assert_eq!(app.session.deck().slides().len(), 2);
    assert!(!app.dirty);
    Ok(())
}

#[test]
fn read_only_never_creates_the_index() -> Result<()> {
    const TEST: &str = "read_only_never_creates_the_index";
    if std::env::var_os("W5_INDEX_CHILD").is_none() {
        let dir = tempdir()?;
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", TEST, "--nocapture"])
            .env("W5_INDEX_CHILD", "1")
            .env("PPTX_DATA_DIR", dir.path())
            .status()?;
        assert!(status.success());
        return Ok(());
    }
    let db = pptx_cli::index::default_db_path();
    let files = tempdir()?;
    for read_only in [true, false] {
        let mut app = StudioApp::blank(false, false)?;
        app.read_only = read_only;
        app.perform_action(ActionId::ToggleFilesDrawer);
        app.ui.files_dir = Some(files.path().into());
        key(&mut app, F(5), Mods::NONE);
        assert_eq!(db.exists(), !read_only);
        assert!(app.ui.slideshow.is_none(), "F5 in the Files drawer indexes");
    }
    Ok(())
}

#[test]
fn f8_switches_language_and_shift_space_switches_the_ime() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    key(&mut app, F(8), Mods::NONE);
    assert!(app.ui.ko && !app.ui.ime_hangul && !app.editor.hangul);
    key(&mut app, Char(' '), Mods::SHIFT);
    assert!(app.ui.ko && app.ui.ime_hangul && app.editor.hangul);
    key(&mut app, F(8), Mods::NONE);
    assert!(!app.ui.ko && app.ui.ime_hangul);
    app.perform_action(ActionId::EditTitle);
    for c in "gks".chars() {
        key(&mut app, Char(c), Mods::NONE);
    }
    key(&mut app, Char(' '), Mods::SHIFT);
    key(&mut app, Char('a'), Mods::NONE);
    assert_eq!((app.draft.as_str(), app.ui.ime_hangul), ("한a", false));
    Ok(())
}

#[test]
fn f5_plays_only_after_a_successful_commit() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    app.perform_action(ActionId::NewSlide);
    let doomed = app.current_slide_id().unwrap();
    app.perform_action(ActionId::EditTitle);
    handle_event(&mut app, Event::Paste("Lost".into()), AREA);
    let gone = [PptxEdit::DeleteSlide { slide_id: doomed }];
    app.session.apply_edits(&gone, &Default::default())?;
    key(&mut app, F(5), Mods::NONE);
    assert!(app.ui.slideshow.is_none());
    assert!(matches!(app.ui.edit_mode, EditMode::InlineText { .. }));
    app.cancel_inline_edit();
    app.select_slide_by_index(0);
    app.perform_action(ActionId::EditTitle);
    handle_event(&mut app, Event::Paste("Kept".into()), AREA);
    key(&mut app, F(5), Mods::SHIFT);
    assert!(app.ui.slideshow.is_some() && matches!(app.ui.edit_mode, EditMode::Normal));
    assert!(app.session.can_undo());
    Ok(())
}

#[test]
fn focus_context_drops_a_stale_contextual_tab() -> Result<()> {
    assert!(RibbonTabId::STANDARD.iter().all(|t| !t.is_contextual()));
    assert!(RibbonTabId::TableLayout.is_contextual());
    assert_eq!(RibbonTabId::ChartFormat.keytip(), "JA");
    assert_eq!(
        FocusContext::Table.tabs(),
        [RibbonTabId::TableDesign, RibbonTabId::TableLayout]
    );
    let mut app = StudioApp::blank(false, false)?;
    pptx_cli::studio::popovers::table_grid_insert(&mut app, 3, 3)?;
    app.sync_focus_context();
    assert_eq!(app.ui.focus_context, FocusContext::Table);
    app.ui.active_tab = RibbonTabId::TableLayout;
    app.perform_action(ActionId::InsertTextBox);
    app.cancel_inline_edit();
    app.sync_focus_context();
    assert_eq!(app.ui.focus_context, FocusContext::Shape);
    assert_eq!(app.ui.active_tab, RibbonTabId::Home);
    assert_eq!(TriState::from_values([true, true]), TriState::On);
    assert_eq!(TriState::from_values([true, false]), TriState::Mixed);
    assert_eq!(TriState::from_values([]), TriState::Off);
    assert_eq!(app.frame_view().bold_state, TriState::Off);
    Ok(())
}

#[test]
fn shortcut_table_routes_conflicting_keys() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    app.perform_action(ActionId::InsertTextBox);
    app.cancel_inline_edit();
    let shape = app.ui.selected_shape_id;
    let both = Mods::CONTROL | Mods::SHIFT;
    key(&mut app, Char('C'), both);
    assert_eq!(app.ui.format_painter, FormatPainterMode::Single);
    key(&mut app, Char('V'), both);
    assert_eq!(app.ui.active_popover, Some(RibbonPopover::PasteSpecialMenu));
    // Esc closes the innermost layer first and keeps the selection.
    key(&mut app, Esc, Mods::NONE);
    assert!(app.ui.active_popover.is_none());
    assert_eq!(app.ui.format_painter, FormatPainterMode::Single);
    key(&mut app, Esc, Mods::NONE);
    assert_eq!(app.ui.format_painter, FormatPainterMode::Off);
    assert_eq!(app.ui.selected_shape_id, shape);
    // Find, then replace, then Esc. The bar takes rows from the top of the canvas.
    for (code, rows) in [('f', 1), ('h', 2)] {
        key(&mut app, Char(code), Mods::CONTROL);
        app.render_pixel_rgba(AREA, CELL).unwrap();
        let (bar, canvas) = (app.layout.find_bar, app.layout.canvas);
        assert_eq!((bar.height, canvas.y), (rows, bar.bottom()));
    }
    key(&mut app, Esc, Mods::NONE);
    assert!(!app.ui.find.open);
    key(&mut app, F(9), Mods::NONE);
    key(&mut app, Char('n'), Mods::NONE);
    assert!(!app.ui.keytips_open && app.ui.active_tab == RibbonTabId::Insert);
    key(&mut app, F(1), Mods::CONTROL);
    assert!(app.ui.ribbon_collapsed);
    key(&mut app, Char('k'), Mods::CONTROL);
    assert!(matches!(app.ui.edit_mode, EditMode::Palette(_)));
    key(&mut app, Esc, Mods::NONE);
    // F4 on a canvas selection still opens the one-line editor in canvas_edit.
    app.perform_action(ActionId::EditSizePos);
    assert!(
        matches!(&app.ui.edit_mode, EditMode::Dialog(d) if d.kind == DialogKind::ShapeGeometry)
    );
    key(&mut app, Esc, Mods::NONE);
    key(&mut app, Esc, Mods::NONE);
    assert!(app.ui.selected_shape_id.is_none());
    key(&mut app, Tab, Mods::NONE);
    assert_eq!(app.ui.selected_shape_id, shape);
    Ok(())
}

// ---- dialogs.rs --------------------------------------------------------------------------------

fn press(state: &mut DialogState, editor: &mut Editor, code: KeyCode, mods: Mods) -> DialogOutcome {
    let ev = Event::Key(KeyEvent::new(code, mods));
    handle_dialog_event(state, editor, &ev, &HitMap::new())
}

fn sample() -> DialogState {
    let quarters = vec![vec!["Q1".into(), "1".into()], vec!["Q2".into(), "2".into()]];
    DialogState::new(
        DialogKind::Custom("sample"),
        false,
        "Sample",
        vec![
            DialogField::text("name", "Name", "").required(),
            DialogField::number("w", "Width", 2., (Some(0.), Some(10.)), 0.5, "in"),
            DialogField::checkbox("lock", "Lock", false),
            DialogField::select("kind", "Kind", &["a", "b", "c"], 0),
            DialogField::grid("data", "Data", vec!["Q".into(), "Sales".into()], quarters),
        ],
    )
}

#[test]
fn dialog_tab_cycles_fields_then_buttons_and_validation_blocks_submit() {
    let (mut s, mut ed) = (sample(), Editor::new(false));
    let mut k = |s: &mut DialogState, code| press(s, &mut ed, code, Mods::NONE);
    assert_eq!(k(&mut s, Enter), DialogOutcome::Redraw);
    assert_eq!(s.fields[0].error.as_deref(), Some("Required"));
    for c in "Deck".chars() {
        k(&mut s, Char(c));
    }
    assert_eq!(s.text("name"), "Deck");
    k(&mut s, Tab);
    k(&mut s, Right);
    assert_eq!(s.number("w"), Some(2.5));
    k(&mut s, Tab);
    k(&mut s, Char(' '));
    assert!(s.checked("lock"));
    k(&mut s, Tab);
    k(&mut s, Left);
    assert_eq!(s.selected_label("kind"), "c");
    k(&mut s, Tab);
    assert_eq!(s.focus, 4);
    // Tab walks the four cells, then confirm, cancel and back to the first field.
    for _ in 0..4 {
        k(&mut s, Tab);
    }
    assert_eq!(s.focus_button, Some(0));
    k(&mut s, Tab);
    assert_eq!(s.focus_button, Some(1));
    assert_eq!(k(&mut s, Enter), DialogOutcome::Cancel);
    k(&mut s, Tab);
    assert_eq!((s.focus, s.focus_button), (0, None));
    assert_eq!(k(&mut s, Enter), DialogOutcome::Submit { secondary: false });
}

#[test]
fn dialog_grid_edits_resizes_and_esc_stops_editing_first() {
    let (mut s, mut ed) = (sample(), Editor::new(false));
    s.focus = 4;
    for code in [Down, Right, Enter, Char('5')] {
        press(&mut s, &mut ed, code, Mods::NONE);
    }
    assert_eq!(s.grid("data").unwrap().1[1][1], "25");
    assert_eq!(
        press(&mut s, &mut ed, Esc, Mods::NONE),
        DialogOutcome::Redraw
    );
    let both = Mods::CONTROL | Mods::SHIFT;
    press(&mut s, &mut ed, Insert, Mods::CONTROL);
    press(&mut s, &mut ed, Insert, both);
    let (headers, rows) = s.grid("data").unwrap();
    assert_eq!((headers.len(), rows.len()), (3, 3));
    assert!(rows.iter().all(|r| r.len() == 3));
    press(&mut s, &mut ed, Delete, both);
    press(&mut s, &mut ed, Delete, Mods::CONTROL);
    let (headers, rows) = s.grid("data").unwrap();
    assert_eq!((headers.len(), rows.len()), (2, 2));
    // Typing replaces a cell, Esc stops the edit, a second Esc cancels.
    press(&mut s, &mut ed, Char('x'), Mods::NONE);
    assert_eq!(
        press(&mut s, &mut ed, Esc, Mods::NONE),
        DialogOutcome::Redraw
    );
    assert_eq!(
        press(&mut s, &mut ed, Esc, Mods::NONE),
        DialogOutcome::Cancel
    );
    let submit = press(&mut s, &mut ed, Enter, Mods::CONTROL);
    assert_eq!(
        submit,
        DialogOutcome::Redraw,
        "the empty required name blocks submit"
    );
}

#[test]
fn dialog_hangul_composes_in_text_and_number_rejects_letters() {
    let (mut s, mut ed) = (sample(), Editor::new(true));
    for c in "gks".chars() {
        press(&mut s, &mut ed, Char(c), Mods::NONE);
    }
    ed.flush();
    assert_eq!(s.text("name"), "한");
    press(&mut s, &mut ed, Tab, Mods::NONE);
    assert_eq!(
        press(&mut s, &mut ed, Char('x'), Mods::NONE),
        DialogOutcome::Ignored
    );
    assert_eq!(s.text("w"), "2");
}

#[test]
fn dialog_painters_record_matching_hits() {
    let mut s = sample();
    s.secondary_label = Some("Apply to all".into());
    s.error = Some("Required".into());
    let area = Rect::new(0, 0, 100, 40);
    let styles = SemanticStyles::new(bitefoundry_theme::editorial_dark());
    let ed = Editor::new(false);
    let mut text_hits = HitMap::new();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 40)).unwrap();
    term.draw(|f| paint_dialog_text(f, area, &styles, &s, &ed, &mut text_hits))
        .unwrap();
    let mut rgba = vec![0; 800 * 640 * 4];
    let mut surf = PixelSurface::new(&mut rgba, 800, 640);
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
    let mut px_hits = HitMap::new();
    assert!(paint_dialog_pixel(&mut ctx, area, (8, 16), &palette, &s, &ed, &mut px_hits).is_some());
    for hits in [&text_hits, &px_hits] {
        for hit in [
            StudioHit::ModalBackdrop,
            StudioHit::ModalCard,
            StudioHit::DialogField(0),
            StudioHit::DialogGridCell(1, 1),
            StudioHit::DialogButton(0),
            StudioHit::DialogButton(1),
            StudioHit::DialogButton(2),
        ] {
            let r = hits
                .find_rect(|h| *h == hit)
                .unwrap_or_else(|| panic!("{hit:?}"));
            assert_eq!(hits.hit(r.x, r.y), Some(hit));
        }
    }
    // A click on a grid cell selects it, and a second click edits it.
    let cell = px_hits
        .find_rect(|h| *h == StudioHit::DialogGridCell(1, 1))
        .unwrap();
    let mut ed = Editor::new(false);
    let down = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: cell.x,
        row: cell.y,
        modifiers: Mods::NONE,
    });
    handle_dialog_event(&mut s, &mut ed, &down, &px_hits);
    handle_dialog_event(&mut s, &mut ed, &down, &px_hits);
    let editing = matches!(
        s.fields[4].kind,
        FieldKind::Grid {
            cursor: (1, 1),
            editing: true,
            ..
        }
    );
    assert!(editing);
    let confirm = DialogState::confirm(
        DialogKind::SaveOverwriteConsent,
        true,
        "덮어쓰기",
        "?",
        "바꾸기",
    );
    let mut hits = HitMap::new();
    paint_dialog_pixel(&mut ctx, area, (8, 16), &palette, &confirm, &ed, &mut hits);
    assert!(hits
        .find_rect(|h| *h == StudioHit::ModalConfirm(true))
        .is_some());
}

#[test]
fn dialog_file_list_navigates_and_picks() -> Result<()> {
    let dir = tempdir()?;
    fs::create_dir(dir.path().join("sub"))?;
    fs::write(dir.path().join("sub").join("deck.md"), "# A")?;
    fs::write(dir.path().join("notes.txt"), "")?;
    let field = DialogField::file_list("file", "File", dir.path().into(), &["md"]).required();
    let mut s = DialogState::new(DialogKind::ImportMarkdown, false, "Import", vec![field]);
    assert_eq!(s.selected_label("file"), "sub");
    let mut ed = Editor::new(false);
    assert_eq!(
        press(&mut s, &mut ed, Enter, Mods::NONE),
        DialogOutcome::Redraw
    );
    assert_eq!(s.selected_label("file"), "deck.md");
    let submit = press(&mut s, &mut ed, Enter, Mods::NONE);
    assert_eq!(submit, DialogOutcome::Submit { secondary: false });
    assert_eq!(
        s.file_path("file"),
        Some(dir.path().join("sub").join("deck.md"))
    );
    for _ in 0..3 {
        press(&mut s, &mut ed, Backspace, Mods::NONE);
    }
    assert_eq!(s.text("file"), "deck");
    Ok(())
}
