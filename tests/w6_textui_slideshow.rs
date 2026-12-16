//! Stage 3B-1 contracts: the Text UI at Milestone 2 parity and the full slideshow
//! (builds, custom shows, auto-advance, grid, help, ink, timer and layered Esc).
use anyhow::Result;
use bitefoundry_pptx::{
    AnimationClass::{Emphasis, Entrance, Exit},
    AnimationNode,
    AnimationTrigger::{AfterPrev, OnClick, WithPrev},
    EditOptions, PptxEdit, SectionInfo,
};
use bitefoundry_theme::{discover_themes, ThemePickerState};
use pptx_cli::studio::{
    export_dialog,
    geom::{ColorTarget, DrawTool, ResizeHandle, ViewMode},
    popovers,
    slideshow::{self, SlideshowOutcome::*},
    ActionId, EditMode, RibbonPopover, RibbonTabId, StudioApp,
    StudioHit::{self, *},
};
use ratatui::{
    backend::TestBackend,
    buffer::Buffer,
    crossterm::event::{
        KeyCode::{self, *},
        KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    },
    layout::Rect,
    style::{Color, Modifier},
    Terminal,
};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};
use unicode_width::UnicodeWidthStr;

/// One text-mode frame through the app, as its text and cells.
fn draw(app: &mut StudioApp, w: u16, h: u16) -> Result<(String, Buffer)> {
    let mut term = Terminal::new(TestBackend::new(w, h))?;
    let mut drawn = Ok(());
    term.draw(|frame| drawn = app.draw_text(frame))?;
    drawn?;
    let buf = term.backend().buffer().clone();
    let mut text = String::new();
    for y in 0..h {
        let mut x = 0;
        while x < w {
            let symbol = buf[(x, y)].symbol();
            text.push_str(symbol);
            x += symbol.width().max(1) as u16;
        }
        text.push('\n');
    }
    Ok((text, buf))
}

fn has(app: &StudioApp, hit: StudioHit) -> bool {
    app.hits.find_rect(|h| *h == hit).is_some()
}

fn key(app: &mut StudioApp, code: KeyCode) -> slideshow::SlideshowOutcome {
    slideshow::handle_slideshow_key(app, KeyEvent::new(code, KeyModifiers::NONE))
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[test]
fn builds_reveal_click_groups_and_wake_only_ahead() {
    let effect = |order, target_shape_id, trigger, class, delay_ms| AnimationNode {
        order,
        target_shape_id,
        trigger,
        class,
        duration_ms: 500,
        delay_ms,
        ..Default::default()
    };
    let anims = [
        effect(0, 10, OnClick, Entrance, 0),
        effect(1, 11, AfterPrev, Entrance, 0),
        effect(2, 12, OnClick, Exit, 0),
        effect(3, 13, WithPrev, Emphasis, 200),
    ];
    let ids = |v: &[u32]| v.iter().copied().collect::<BTreeSet<_>>();
    assert_eq!(slideshow::build_steps(&anims), 2);
    // Before the first click both entrances wait; the exit target still shows.
    assert_eq!(slideshow::hidden_for_build(&anims, 0, 0), ids(&[10, 11]));
    // The after-previous entrance waits for the first one to finish.
    assert_eq!(slideshow::hidden_for_build(&anims, 1, 0), ids(&[11]));
    assert_eq!(slideshow::hidden_for_build(&anims, 1, 600), ids(&[]));
    assert_eq!(slideshow::hidden_for_build(&anims, 2, 0), ids(&[12]));
    assert_eq!(slideshow::next_build_due(&anims, 1, 0), Some(500));
    assert_eq!(slideshow::next_build_due(&anims, 1, 500), Some(1000));
    assert_eq!(slideshow::next_build_due(&anims, 1, 1000), None);
    assert_eq!(slideshow::next_build_due(&anims, 2, 0), Some(200));
}

#[test]
fn custom_show_and_auto_advance_settle_without_busy_ticks() -> Result<()> {
    let mut app = StudioApp::blank(false, true)?;
    for _ in 0..3 {
        app.perform_action(ActionId::NewSlide);
    }
    let ids: Vec<u32> = (app.session.deck().slides().iter())
        .map(|s| s.slide_id)
        .collect();
    app.select_slide_by_index(1);
    app.perform_action(ActionId::ToggleSlideHidden);
    app.start_slideshow(false);
    let show = app.ui.slideshow.as_mut().unwrap();
    show.custom_show_slides = Some(vec![ids[3], ids[1], ids[2]]);
    let order = slideshow::deck_slide_order(app.session.deck(), show);
    assert_eq!(order, [3, 2], "hidden slides stay out of a custom show");

    let t0 = Instant::now();
    assert_eq!(slideshow::tick(&mut app, t0), RedrawBase);
    assert_eq!(app.current_slide_index(), 3);
    // A settled slide asks for nothing and leaves no wake-up behind it.
    assert_eq!(slideshow::tick(&mut app, t0 + ms(10)), Ignored);
    let show = app.ui.slideshow.as_mut().unwrap();
    assert!(show.anim_due.is_none_or(|due| due > t0));

    show.advance_ms = Some(1000);
    assert_eq!(slideshow::tick(&mut app, t0 + ms(500)), Ignored);
    assert_eq!(slideshow::tick(&mut app, t0 + ms(1000)), RedrawBase);
    assert_eq!(app.current_slide_index(), 2);
    // The last slide drops its timing instead of retrying on every tick.
    app.ui.slideshow.as_mut().unwrap().advance_ms = Some(1000);
    assert_eq!(slideshow::tick(&mut app, t0 + ms(5000)), RedrawBase);
    assert_eq!(app.current_slide_index(), 2);
    assert_eq!(app.ui.slideshow.as_ref().unwrap().advance_ms, None);
    assert_eq!(slideshow::tick(&mut app, t0 + ms(6000)), Ignored);
    Ok(())
}

#[test]
fn show_grid_help_ink_timer_and_layered_escape() -> Result<()> {
    let mut app = StudioApp::blank(false, true)?;
    app.perform_action(ActionId::NewSlide);
    app.start_slideshow(false);
    slideshow::tick(&mut app, Instant::now());
    let area = Rect::new(0, 0, 100, 30);
    draw(&mut app, area.width, area.height)?;
    let show = |app: &StudioApp| app.ui.slideshow.clone().unwrap();

    // The grid picks a slide with the arrows and jumps on Enter.
    assert_eq!(key(&mut app, Char('g')), RedrawOverlay);
    assert!(show(&app).grid_open);
    key(&mut app, Right);
    assert_eq!(key(&mut app, Enter), RedrawBase);
    assert!(!show(&app).grid_open && app.current_slide_index() == 1);

    key(&mut app, Char('?'));
    assert!(draw(&mut app, 100, 30)?.0.contains("Esc"));
    key(&mut app, Esc);
    assert!(!show(&app).help_open && app.ui.slideshow.is_some());

    // The presenter view lists the next slide and the notes.
    key(&mut app, Char('p'));
    let (text, _) = draw(&mut app, 100, 30)?;
    assert!(
        text.contains("Notes") && text.contains("End of show"),
        "{text}"
    );
    key(&mut app, Char('p'));

    // Ink draws on the shown slide and C clears it.
    key(&mut app, Char('i'));
    assert_eq!(show(&app).ink_tool, DrawTool::Pen);
    let id = app.current_slide_id().unwrap();
    for (kind, column) in [
        (MouseEventKind::Down(MouseButton::Left), 40),
        (MouseEventKind::Drag(MouseButton::Left), 50),
    ] {
        let mouse = MouseEvent {
            kind,
            column,
            row: 15,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            slideshow::handle_slideshow_mouse(&mut app, mouse, area),
            RedrawOverlay
        );
    }
    assert_eq!(show(&app).ink_strokes[&id][0].points_norm.len(), 2);
    assert!(draw(&mut app, 100, 30)?.0.contains('•'));
    key(&mut app, Char('c'));
    assert!(!show(&app).ink_strokes.contains_key(&id));

    // T pauses the presenter clock and R starts it over.
    key(&mut app, Char('t'));
    assert!(show(&app).timer_paused);
    key(&mut app, Char('r'));
    assert_eq!(show(&app).timer_accum_ms, 0);
    key(&mut app, Char('t'));
    assert!(!show(&app).timer_paused);

    // Each Esc closes one layer: digits, then blank, then ink, then the show.
    key(&mut app, Char('1'));
    key(&mut app, Char('b'));
    for check in [
        |s: &pptx_cli::studio::SlideshowState| s.jump_digits.is_empty() && s.blackout,
        |s: &pptx_cli::studio::SlideshowState| !s.blackout && s.ink_tool == DrawTool::Pen,
        |s: &pptx_cli::studio::SlideshowState| s.ink_tool == DrawTool::Select,
    ] {
        assert_ne!(key(&mut app, Esc), Exited);
        assert!(check(&show(&app)));
    }
    assert_eq!(key(&mut app, Esc), Exited);
    assert!(app.ui.slideshow.is_none());
    Ok(())
}

#[test]
fn ribbon_status_handles_merged_cells_and_notes_rule() -> Result<()> {
    let mut app = StudioApp::blank(false, true)?;
    app.perform_action(ActionId::NewSlide);
    popovers::table_grid_insert(&mut app, 2, 3)?;
    app.sync_focus_context();
    let table = app.ui.selected_shape_id.unwrap();
    let (text, _) = draw(&mut app, 160, 45)?;
    // The table's own tabs join the standard ones.
    assert!(has(&app, RibbonTab(RibbonTabId::TableDesign)));
    assert!(has(&app, RibbonTab(RibbonTabId::Home)));
    for handle in [
        ResizeHandle::NW,
        ResizeHandle::NE,
        ResizeHandle::SW,
        ResizeHandle::SE,
    ] {
        assert!(has(&app, TextShapeHandle(table, handle)));
    }
    assert!(has(&app, TextShapeRotate(table)));
    for hit in [
        StatusViewMode(ViewMode::SlideSorter),
        StatusZoomOut,
        StatusZoomIn,
        StatusZoomFit,
        StatusMouseCapture,
        NotesDivider,
        Action(ActionId::EditNotes),
    ] {
        assert!(has(&app, hit), "{hit:?}");
    }
    assert!(text.contains("─ ▾ Speaker notes ─") && text.contains("Mouse:"));

    // A merged cell takes one hit across the columns it spans.
    let width = |app: &StudioApp, r, c| app.hits.find_rect(|h| *h == TableCell(table, r, c));
    let single = width(&app, 1, 0).unwrap().width;
    app.ui.table_selection = Some((table, (0, 0), (0, 1)));
    app.perform_action(ActionId::TableMergeCells);
    draw(&mut app, 160, 45)?;
    assert!(width(&app, 0, 1).is_none());
    assert_eq!(width(&app, 0, 0).unwrap().width, single * 2 + 1);
    assert_eq!(width(&app, 1, 1).unwrap().width, single);
    Ok(())
}

#[test]
fn sorter_master_focus_and_sections() -> Result<()> {
    let mut app = StudioApp::blank(true, true)?;
    app.perform_action(ActionId::NewSlide);
    let ids: Vec<u32> = (app.session.deck().slides().iter())
        .map(|s| s.slide_id)
        .collect();

    app.perform_action(ActionId::ViewSlideSorter);
    draw(&mut app, 120, 36)?;
    for id in &ids {
        assert!(has(&app, SorterSlide(*id)));
    }

    app.perform_action(ActionId::ViewSlideMaster);
    let (text, _) = draw(&mut app, 120, 36)?;
    assert!(has(&app, MasterPart(0)) && has(&app, MasterPart(1)));
    assert!(text.contains("╌"), "master placeholders are dashed: {text}");
    assert!(app
        .hits
        .entries()
        .iter()
        .any(|(_, h)| matches!(h, CanvasShape(_))));

    app.perform_action(ActionId::ViewFocus);
    let (text, _) = draw(&mut app, 120, 36)?;
    assert!(has(&app, FocusExit) && text.contains("집중 모드 끝내기"));

    app.perform_action(ActionId::ViewNormal);
    let section = SectionInfo {
        id: "{11111111-2222-3333-4444-555555555555}".into(),
        name: "Intro".into(),
        slide_ids: ids.clone(),
    };
    let edit = PptxEdit::UpsertSection(section);
    app.session.apply_edits(&[edit], &EditOptions::default())?;
    let (text, _) = draw(&mut app, 120, 36)?;
    assert!(text.contains("▾ Intro"), "{text}");
    assert!(has(&app, SectionHeader(0)) && has(&app, SectionToggle(0)));
    let section = app.session.deck().sections()[0].id.clone();
    app.ui.collapsed_sections.insert(section);
    draw(&mut app, 120, 36)?;
    assert!(ids.iter().all(|id| !has(&app, FilmstripSlide(*id))));
    Ok(())
}

#[test]
fn editor_popovers_theme_picker_and_print() -> Result<()> {
    let mut app = StudioApp::blank(true, true)?;
    // A wrapped multi-line draft with the composing syllable underlined.
    app.perform_action(ActionId::EditNotes);
    app.draft = "첫 줄\n둘째 줄 ".into();
    app.editor.caret = app.draft.len();
    for ch in "gks".chars() {
        app.editor.edit(
            &mut app.draft,
            KeyEvent::new(Char(ch), KeyModifiers::NONE),
            true,
        );
    }
    let (text, buf) = draw(&mut app, 120, 36)?;
    assert!(
        text.contains("첫 줄") && text.contains("둘째 줄 한"),
        "{text}"
    );
    let syllable = (buf.content.iter()).find(|c| c.symbol() == "한").unwrap();
    assert!(syllable.modifier.contains(Modifier::UNDERLINED));
    app.commit_inline_edit();

    // Color choices show their color.
    app.ui.active_popover = Some(RibbonPopover::ColorPicker(ColorTarget::Fill));
    let (_, buf) = draw(&mut app, 120, 36)?;
    let swatches: BTreeSet<_> = (app.hits.entries().iter())
        .filter(|(_, h)| matches!(h, PopoverItem(_)))
        .map(|(r, _)| buf[(r.x + 1, r.y)].bg)
        .filter(|bg| matches!(bg, Color::Rgb(..)))
        .map(|bg| format!("{bg:?}"))
        .collect();
    assert!(swatches.len() > 3, "{swatches:?}");

    app.ui.active_popover = Some(RibbonPopover::FontPicker);
    app.ui.font_filter = "Noto".into();
    let (text, _) = draw(&mut app, 120, 36)?;
    assert!(has(&app, PopoverSearchInput) && text.contains("/ Noto"));
    app.ui.active_popover = None;

    app.theme_picker = Some(ThemePickerState::new(discover_themes(&[]), "default"));
    app.ui.edit_mode = EditMode::ThemePicker;
    draw(&mut app, 120, 36)?;
    assert!(has(&app, ThemePickerRow(0)) && has(&app, ThemePickerBackdrop));
    app.ui.edit_mode = EditMode::Normal;

    export_dialog::open(&mut app, ActionId::PrintDeck);
    assert!(draw(&mut app, 120, 36)?.0.contains("PDF로 저장"));
    app.ui.edit_mode = EditMode::Normal;

    app.perform_action(ActionId::FindText);
    draw(&mut app, 120, 36)?;
    // The shared find bar (painted after the text UI) sits over the canvas.
    assert!(has(&app, FindInput) && has(&app, FindClose));
    Ok(())
}
