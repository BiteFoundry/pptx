mod common;
use axum::{body::Body, http::Request, Router};
use bitefoundry_mcp::{
    assert_mcp_schema_portable, assert_tool_annotations_contract, tool_catalog,
    validate_schema_additional_properties, OpMode, DEFAULT_MAX_OUTPUT_CHARS,
};
use bitefoundry_pptx::{
    blank, xml_util::REL_VBA_PROJECT, EditOptions, PptxDeck, PptxEdit, WorkingParts,
};
use bitefoundry_xlsx::{CellCoord, CellValue, XlsxWorkbook};
use clap::CommandFactory;
use http_body_util::BodyExt;
use pptx_cli::{
    api,
    audit::SlideAudit,
    cli::{Cli, ProtocolArg},
    mcp::catalog::{CATALOG, TOOLS},
    ops::{OpsError, PathScope},
    serve,
    session::{DeckSession, SaveOptions},
};
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};
use tempfile::tempdir;
use tower::ServiceExt;

mod studio {
    use pptx_cli::studio::{
        input::{handle_event, InputOutcome},
        ActionId, DrawerKind, EditMode, RibbonPopover, StudioApp, StudioHit,
    };
    use ratatui::{
        crossterm::event::{
            Event,
            KeyCode::*,
            KeyEvent, KeyModifiers as Mods,
            MouseButton::Left as Button,
            MouseEvent,
            MouseEventKind::{self, Down as Press, Drag, Moved, Up as Release},
        },
        layout::Rect,
    };

    const AREA: Rect = Rect::new(0, 0, 160, 48);
    const CELL: (u16, u16) = (9, 18);

    fn key(
        app: &mut StudioApp,
        code: ratatui::crossterm::event::KeyCode,
        mods: Mods,
    ) -> InputOutcome {
        handle_event(app, Event::Key(KeyEvent::new(code, mods)), AREA)
    }

    fn mouse(app: &mut StudioApp, kind: MouseEventKind, column: u16, row: u16) -> InputOutcome {
        handle_event(
            app,
            Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: Mods::NONE,
            }),
            AREA,
        )
    }

    fn capture(app: &mut StudioApp) -> Vec<u8> {
        let (w, h, rgba) = app.render_pixel_rgba(AREA, CELL).unwrap();
        assert_eq!((w, h, rgba.len()), (1440, 864, 1440 * 864 * 4));
        assert!(rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        rgba
    }

    fn target(app: &StudioApp, hit: StudioHit) -> Rect {
        app.hits.find_rect(|h| *h == hit).unwrap()
    }

    #[test]
    fn pixel_studio_show_resize_and_text_round_trip() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        app.perform_action(ActionId::NewSlide);
        app.perform_action(ActionId::InsertRect);
        let selection = (app.current_slide_id(), app.ui.selected_shape_id);
        let dark = capture(&mut app);
        app.perform_action(ActionId::ToggleTheme);
        let light = capture(&mut app);
        assert_ne!(&dark[..4096], &light[..4096]);
        assert!(app.thumbs.cache_hits() >= 2);
        key(&mut app, F(5), Mods::NONE);
        assert_eq!(app.current_slide_index(), 0);
        let show = capture(&mut app);
        assert!(app.hits.is_empty());
        assert_eq!(key(&mut app, Char('l'), Mods::NONE), InputOutcome::Overlay);
        assert_eq!(mouse(&mut app, Moved, 80, 24), InputOutcome::Overlay);
        assert!(show != capture(&mut app));
        let resized = Rect::new(0, 0, 92, 28);
        assert_eq!(
            handle_event(&mut app, Event::Resize(92, 28), resized),
            InputOutcome::Base
        );
        let (w, h, _) = app.render_pixel_rgba(resized, (8, 16)).unwrap();
        assert_eq!((w, h), (736, 448));
        assert_eq!(app.layout.canvas, resized);
        key(&mut app, F(6), Mods::NONE);
        assert!(app.text_ui && app.ui.slideshow.is_none());
        key(&mut app, F(6), Mods::NONE);
        assert!(!app.text_ui);
        assert_eq!(
            selection,
            (app.current_slide_id(), app.ui.selected_shape_id)
        );
        key(&mut app, F(5), Mods::SHIFT);
        assert_eq!(app.current_slide_index(), 1);
        key(&mut app, Esc, Mods::NONE);
        assert_eq!(
            selection,
            (app.current_slide_id(), app.ui.selected_shape_id)
        );
        Ok(())
    }

    #[test]
    fn unicode_inline_notes_palette_and_shape_selection() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        key(&mut app, F(2), Mods::NONE);
        for k in [
            Char('첫'),
            Char('장'),
            Left,
            Char(' '),
            End,
            Backspace,
            Char('발'),
            Char('표'),
            Enter,
        ] {
            key(&mut app, k, Mods::NONE);
        }
        assert_eq!(
            app.session.deck().slides()[0].title.as_deref(),
            Some("첫 발표")
        );
        let area = Rect::new(3, 2, 110, 32);
        app.render_pixel_rgba(area, CELL).unwrap();
        let shape = &app.session.deck().shapes(256)?[0];
        assert_eq!(shape.placeholder.as_ref().unwrap().kind, "ctrTitle");
        assert!(shape.raw_xfrm.is_none());
        let [x, y] = app.viewport.norm_to_px([0.5, 0.39]);
        let (x, y) = ((x / 9.) as u16, (y / 18.) as u16);
        mouse(&mut app, Press(Button), x, y);
        assert!(app.ui.selected_shape_id.is_some());
        mouse(&mut app, Press(Button), x, y);
        assert_eq!(app.draft, "첫 발표");
        key(&mut app, Esc, Mods::NONE);
        key(&mut app, Char('N'), Mods::CONTROL | Mods::SHIFT);
        let epoch = app.deck_epoch;
        for k in [Char('가'), Enter, Char('나')] {
            assert_eq!(key(&mut app, k, Mods::NONE), InputOutcome::NotesOnly);
        }
        assert_eq!(app.deck_epoch, epoch);
        for text in [true, false] {
            assert_eq!(key(&mut app, F(6), Mods::NONE), InputOutcome::Base);
            assert_eq!(app.text_ui, text);
            assert_eq!(app.draft, "가\n나");
            assert_eq!(app.editor.caret, app.draft.len());
            assert!(app.active_notes_text().is_empty());
        }
        key(&mut app, Enter, Mods::CONTROL);
        assert_eq!(app.active_notes_text(), "가\n나");
        key(&mut app, Char('k'), Mods::CONTROL);
        handle_event(&mut app, Event::Paste("F6".into()), AREA);
        app.render_pixel_rgba(Rect::new(0, 0, 80, 24), CELL)
            .unwrap();
        let r = target(&app, StudioHit::ModalItem(ActionId::ToggleTextUi as usize));
        mouse(&mut app, Press(Button), r.x, r.y);
        assert!(app.text_ui && matches!(app.ui.edit_mode, EditMode::Normal));
        Ok(())
    }

    #[test]
    fn save_open_confirm_and_external_changes() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("draft.pptx");
        let mut app = StudioApp::blank(false, false)?;
        key(&mut app, Char('s'), Mods::CONTROL | Mods::SHIFT);
        assert!(matches!(app.ui.edit_mode, EditMode::SaveAs));
        handle_event(&mut app, Event::Paste(path.display().to_string()), AREA);
        key(&mut app, Enter, Mods::NONE);
        assert!(path.exists());
        key(&mut app, F(2), Mods::NONE);
        handle_event(&mut app, Event::Paste("Review".into()), AREA);
        key(&mut app, Enter, Mods::NONE);
        key(&mut app, Delete, Mods::NONE);
        assert!(matches!(app.ui.edit_mode, EditMode::Confirm(_)));
        key(&mut app, Char('n'), Mods::NONE);
        assert!(app.dirty);
        std::fs::write(&path, super::KR)?;
        key(&mut app, Char('s'), Mods::CONTROL);
        assert!(
            app.dirty
                && app
                    .toasts
                    .current()
                    .unwrap()
                    .message
                    .contains("changed on disk")
        );
        assert_eq!(std::fs::read(&path)?, super::KR);
        key(&mut app, Char('o'), Mods::CONTROL);
        key(&mut app, Char('y'), Mods::NONE);
        assert!(matches!(app.ui.edit_mode, EditMode::OpenPath));
        handle_event(&mut app, Event::Paste(path.display().to_string()), AREA);
        key(&mut app, Enter, Mods::NONE);
        assert!(!app.dirty);
        assert_eq!(app.session.deck().slides().len(), 2);
        Ok(())
    }

    fn frame(app: &mut StudioApp, area: Rect) -> String {
        if !app.text_ui {
            app.render_pixel_rgba(area, CELL).unwrap();
            return String::new();
        }
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(area.width, area.height))
                .unwrap();
        terminal.draw(|f| app.draw_text(f).unwrap()).unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    fn press(app: &mut StudioApp, hit: StudioHit) {
        let r = target(app, hit);
        assert_eq!(app.hits.hit(r.x, r.y), Some(hit));
        mouse(app, Press(Button), r.x, r.y);
        mouse(app, Release(Button), r.x, r.y);
    }

    #[test]
    fn placeholder_to_multiline_body_and_first_click_notes_save() -> anyhow::Result<()> {
        use StudioHit::*;
        for text in [false, true] {
            let mut app = StudioApp::blank(true, text)?;
            frame(&mut app, AREA);
            if text {
                press(&mut app, Placeholder(0));
            } else {
                let [x, y] = app.viewport.norm_to_px([0.5, 0.39]);
                mouse(&mut app, Press(Button), (x / 9.) as u16, (y / 18.) as u16);
            }
            assert!(app.manip.text_draft.is_some() && !app.dirty);
            for c in "gks".chars() {
                key(&mut app, Char(c), Mods::NONE);
            }
            assert_eq!(app.draft, "한");
            frame(&mut app, AREA);
            press(&mut app, Action(ActionId::NewSlide));
            assert_eq!(app.session.deck().slides().len(), 2);
            assert_eq!(app.session.deck().slides()[0].title.as_deref(), Some("한"));
            assert_eq!(app.frame_view().active_layout_name, "TitleAndContent");
            app.perform_action(ActionId::EditBody);
            handle_event(&mut app, Event::Paste("A".into()), AREA);
            key(&mut app, Enter, Mods::SHIFT);
            handle_event(&mut app, Event::Paste("B".into()), AREA);
            assert_eq!(app.draft, "A\nB");
            frame(&mut app, AREA);
            press(&mut app, NotesArea);
            assert!(matches!(
                app.ui.edit_mode,
                EditMode::InlineText { is_notes: true, .. }
            ));
            let id = app.ui.selected_slide_id;
            assert_eq!(app.session.deck().shapes(id)?.len(), 1);
            handle_event(&mut app, Event::Paste("talk".into()), AREA);
            frame(&mut app, AREA);
            press(&mut app, Action(ActionId::Save));
            assert_eq!(app.active_notes_text(), "talk");
            assert!(matches!(app.ui.edit_mode, EditMode::SaveAs));
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("notes.pptx");
            handle_event(&mut app, Event::Paste(path.display().to_string()), AREA);
            key(&mut app, Enter, Mods::NONE);
            app.perform_action(ActionId::ToggleNotes);
            handle_event(&mut app, Event::Paste("!".into()), AREA);
            key(&mut app, Char('s'), Mods::CONTROL);
            assert!(!app.dirty);
            let deck = super::PptxDeck::open(path)?;
            assert_eq!(
                deck.notes(id)?.unwrap().body.paragraphs[0].runs[0].text,
                "talk!"
            );
            app.perform_action(ActionId::EditNotes);
            handle_event(&mut app, Event::Paste("cancel".into()), AREA);
            key(&mut app, Esc, Mods::NONE);
            assert_eq!(app.active_notes_text(), "talk!");
        }
        Ok(())
    }

    #[test]
    fn galleries_context_menu_and_one_step_last_slide_reset() -> anyhow::Result<()> {
        use StudioHit::*;
        for text in [true, false] {
            let mut app = StudioApp::blank(false, text)?;
            frame(&mut app, AREA);
            press(&mut app, StatusLayout);
            frame(&mut app, AREA);
            press(&mut app, ModalCard);
            assert_eq!(app.ui.active_popover, Some(RibbonPopover::LayoutGallery));
            press(&mut app, PopoverItem(4));
            assert_eq!(app.frame_view().active_layout_name, "Blank");
            app.perform_action(ActionId::ThemeGallery);
            frame(&mut app, AREA);
            let epoch = app.deck_epoch;
            press(&mut app, PopoverItem(1));
            assert_eq!(app.deck_epoch, epoch + 1, "{:?}", app.toasts.current());
            let old = app.current_slide_id();
            key(&mut app, Delete, Mods::NONE);
            assert_eq!(app.frame_view().active_layout_name, "Title");
            assert_ne!(app.current_slide_id(), old);
            key(&mut app, Char('z'), Mods::CONTROL);
            assert_eq!(app.current_slide_id(), old);
            assert_eq!(app.session.deck().slides().len(), 1);
            frame(&mut app, AREA);
            let r = target(&app, FilmstripSlide(old.unwrap()));
            mouse(
                &mut app,
                Press(ratatui::crossterm::event::MouseButton::Right),
                r.x,
                r.y,
            );
            frame(&mut app, AREA);
            press(&mut app, ContextMenuItem(1));
            assert_eq!(app.session.deck().slides().len(), 2);
            assert_eq!(app.current_slide_index(), 1);
        }
        Ok(())
    }

    #[test]
    fn shape_gallery_inspector_and_text_shortcuts_preserve_selection() -> anyhow::Result<()> {
        use bitefoundry_pptx::{ShapeKind, TextAlign};
        use StudioHit::*;
        for text in [true, false] {
            let mut app = StudioApp::blank(false, text)?;
            app.perform_action(ActionId::ShapeGallery);
            frame(&mut app, AREA);
            press(&mut app, PopoverItem(1));
            let id = app.ui.selected_shape_id.unwrap();
            key(&mut app, Enter, Mods::NONE);
            handle_event(&mut app, Event::Paste("Callout".into()), AREA);
            key(&mut app, Char('a'), Mods::CONTROL);
            for c in ['b', 'i', 'u'] {
                key(&mut app, Char(c), Mods::CONTROL);
            }
            key(&mut app, Char('>'), Mods::CONTROL | Mods::SHIFT);
            key(&mut app, Enter, Mods::CONTROL);
            key(&mut app, Char('1'), Mods::CONTROL);
            assert_eq!(app.right_drawer.as_ref().unwrap().kind, DrawerKind::Format);
            frame(&mut app, AREA);
            press(&mut app, FormatField(5));
            app.perform_action(ActionId::FontFamily);
            frame(&mut app, AREA);
            press(&mut app, PopoverItem(1));
            app.perform_action(ActionId::ShapeFill);
            frame(&mut app, AREA);
            press(&mut app, PopoverItem(2));
            assert_eq!(app.ui.selected_shape_id, Some(id));
            let shape = &app.session.deck().shapes(256)?[0];
            let ShapeKind::Shape {
                text: Some(body),
                fill,
                ..
            } = &shape.kind
            else {
                panic!()
            };
            assert_eq!(body.paragraphs[0].style.align, Some(TextAlign::Center));
            let run = &body.paragraphs[0].runs[0];
            assert_eq!(run.text, "Callout");
            assert_eq!(run.style.bold, Some(true));
            assert_eq!(run.style.italic, Some(true));
            assert_eq!(run.style.underline.as_deref(), Some("sng"));
            assert_eq!(run.style.size_100pt, Some(2200));
            assert_eq!(run.style.latin.as_deref(), Some("Arial"));
            assert!(matches!(
                fill,
                bitefoundry_pptx::FillSpec::Solid(bitefoundry_pptx::ColorSpec::Srgb(
                    [210, 71, 38],
                    _
                ))
            ));
            app.perform_action(ActionId::DeleteSlide);
            assert!(app.session.deck().shapes(256)?.is_empty());
            assert_eq!(app.current_slide_id(), Some(256));
        }
        Ok(())
    }

    #[test]
    fn text_inline_bar_leaves_subtitle_clickable() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(false, true)?;
        frame(&mut app, AREA);
        press(&mut app, StudioHit::Placeholder(0));
        key(&mut app, Char('T'), Mods::NONE);
        let rendered = frame(&mut app, AREA);
        let bar = target(&app, StudioHit::ModalCard);
        assert!(bar.y >= app.layout.canvas.y && bar.height >= 3);
        assert!(rendered.contains("Enter newline · Ctrl/Alt+Enter done · Esc cancel"));
        let subtitle = app
            .hits
            .entries()
            .iter()
            .find_map(|(r, h)| {
                (matches!(h, StudioHit::Placeholder(_)) && r.y >= bar.bottom()).then_some(*h)
            })
            .unwrap();
        press(&mut app, subtitle);
        assert_eq!(app.session.deck().slides()[0].title.as_deref(), Some("T"));
        assert!(app.manip.text_draft.is_some());
        key(&mut app, Char('S'), Mods::NONE);
        key(&mut app, Enter, Mods::CONTROL);
        let shapes = app.session.deck().shapes(256)?;
        assert_eq!(shapes[1].placeholder.as_ref().unwrap().kind, "subTitle");
        Ok(())
    }

    #[test]
    fn keyboard_shapes_and_size_picker_in_both_views() -> anyhow::Result<()> {
        use pptx_cli::studio::RibbonTabId;
        use StudioHit::*;
        for text in [true, false] {
            let mut app = StudioApp::blank(false, text)?;
            frame(&mut app, AREA);
            press(&mut app, RibbonTab(RibbonTabId::Insert));
            frame(&mut app, AREA);
            press(&mut app, Action(ActionId::ShapeGallery));
            key(&mut app, Down, Mods::NONE);
            assert_eq!(app.ui.popover_selected, app.ui.popover_cols);
            frame(&mut app, AREA);
            key(&mut app, Enter, Mods::NONE);
            assert!(app.ui.active_popover.is_none());
            assert!(app.ui.selected_shape_id.is_some());
            key(&mut app, Enter, Mods::NONE);
            key(&mut app, Char('A'), Mods::NONE);
            key(&mut app, Esc, Mods::NONE);
            frame(&mut app, AREA);
            press(&mut app, RibbonTab(RibbonTabId::Home));
            frame(&mut app, AREA);
            press(&mut app, Action(ActionId::FontSize));
            assert_eq!(app.ui.active_popover, Some(RibbonPopover::FontSizePicker));
            frame(&mut app, AREA);
            press(&mut app, PopoverItem(5));
            let size = |app: &StudioApp| {
                let shape = &app.session.deck().shapes(256).unwrap()[0];
                let bitefoundry_pptx::ShapeKind::Shape { text: Some(t), .. } = &shape.kind else {
                    panic!()
                };
                t.paragraphs[0].runs[0].style.size_100pt
            };
            assert_eq!(size(&app), Some(2000));
            frame(&mut app, AREA);
            press(&mut app, Action(ActionId::FontSize));
            assert_eq!(app.ui.popover_selected, 5);
            for code in [Down, Down, Up, Enter] {
                key(&mut app, code, Mods::NONE);
            }
            assert_eq!(size(&app), Some(2400));
            app.perform_action(ActionId::FontSize);
            key(&mut app, Esc, Mods::NONE);
            assert!(app.ui.active_popover.is_none());
            assert_eq!(size(&app), Some(2400));
            app.perform_action(ActionId::FontSizeUp);
            app.perform_action(ActionId::FontSize);
            let labels = pptx_cli::studio::text_ui::popover_items(&app.frame_view(), &app.hits);
            assert_eq!(labels[app.ui.popover_selected], "25");
            key(&mut app, Enter, Mods::NONE);
            assert_eq!(size(&app), Some(2500));
        }
        Ok(())
    }

    #[test]
    fn table_cell_single_click_and_bidirectional_typing() -> anyhow::Result<()> {
        for text in [true, false] {
            let mut app = StudioApp::blank(false, text)?;
            pptx_cli::studio::popovers::table_grid_insert(&mut app, 3, 3)?;
            let id = app.ui.selected_shape_id.unwrap();
            app.select_slide(256);
            frame(&mut app, AREA);
            if text {
                press(&mut app, StudioHit::TableCell(id, 1, 1));
            } else {
                let [x, y] = app.viewport.norm_to_px([0.5, 0.5]);
                for kind in [Press(Button), Release(Button)] {
                    mouse(&mut app, kind, (x / 9.) as u16, (y / 18.) as u16);
                }
            }
            for (col, value, code, mods) in [
                (1, "CellA", Tab, Mods::NONE),
                (2, "CellB", BackTab, Mods::SHIFT),
                (1, "!", Enter, Mods::CONTROL),
            ] {
                frame(&mut app, AREA);
                assert_eq!(app.ui.table_cell, Some((id, 1, col)));
                assert!(app.manip.text_draft.is_some());
                for c in value.chars() {
                    key(&mut app, Char(c), Mods::NONE);
                }
                key(&mut app, code, mods);
            }
            assert!(matches!(app.ui.edit_mode, EditMode::Normal));
            let row = &app.session.deck().tables(256)?[0].1.rows[1];
            assert_eq!(row.cells[1].text.paragraphs[0].runs[0].text, "CellA!");
            assert_eq!(row.cells[2].text.paragraphs[0].runs[0].text, "CellB");
        }
        Ok(())
    }

    #[test]
    fn table_cell_click_tab_and_outside_commit() -> anyhow::Result<()> {
        for text in [true, false] {
            let mut app = StudioApp::blank(false, text)?;
            pptx_cli::studio::popovers::table_grid_insert(&mut app, 3, 3)?;
            let id = app.ui.selected_shape_id.unwrap();
            frame(&mut app, AREA);
            if text {
                press(&mut app, StudioHit::TableCell(id, 1, 1));
            } else {
                let [x, y] = app.viewport.norm_to_px([0.5, 0.5]);
                for kind in [Press(Button), Release(Button)] {
                    mouse(&mut app, kind, (x / 9.) as u16, (y / 18.) as u16);
                }
            }
            assert_eq!(app.ui.table_cell, Some((id, 1, 1)));
            assert!(app.manip.text_draft.is_some());
            handle_event(&mut app, Event::Paste("A".into()), AREA);
            key(&mut app, Tab, Mods::NONE);
            assert_eq!(app.ui.table_cell, Some((id, 1, 2)));
            handle_event(&mut app, Event::Paste("B".into()), AREA);
            frame(&mut app, AREA);
            press(&mut app, StudioHit::Action(ActionId::NewSlide));
            let table = &app.session.deck().tables(256)?[0].1;
            assert_eq!(table.rows[1].cells[1].text.paragraphs[0].runs[0].text, "A");
            assert_eq!(table.rows[1].cells[2].text.paragraphs[0].runs[0].text, "B");
            assert_eq!(app.current_slide_index(), 1);
            assert!(app.ui.table_cell.is_none());
        }
        Ok(())
    }

    #[test]
    fn insert_link_picture_connector_chart_and_reopen() -> anyhow::Result<()> {
        use bitefoundry_pptx::{HyperlinkAction, ShapeKind};
        use ActionId::*;
        let tmp = tempfile::tempdir()?;
        let picture = tmp.path().join("image.png");
        image::RgbaImage::from_pixel(4, 3, image::Rgba([21, 78, 220, 255])).save(&picture)?;
        let mut app = StudioApp::blank(false, false)?;
        app.perform_action(NewSlide);
        app.select_slide(256);
        app.perform_action(InsertTextBox);
        assert!(app.manip.text_draft.is_some() && app.draft.is_empty());
        handle_event(&mut app, Event::Paste("Next".into()), AREA);
        key(&mut app, Enter, Mods::CONTROL);
        let id = app.ui.selected_shape_id;
        for url in ["https://example.org/", "#slide:257"] {
            assert_eq!(app.ui.selected_shape_id, id);
            app.perform_action(InsertHyperlink);
            if url.starts_with('#') {
                // Link to: Slide in this deck, then the second slide.
                for code in [Right, Tab, Tab, Right] {
                    key(&mut app, code, Mods::NONE);
                }
            } else {
                key(&mut app, Tab, Mods::NONE);
                handle_event(&mut app, Event::Paste(url.into()), AREA);
            }
            key(&mut app, Enter, Mods::NONE);
            assert!(
                matches!(app.ui.edit_mode, EditMode::Normal),
                "{:?}",
                app.toasts.current()
            );
            let ShapeKind::Shape {
                text: Some(body), ..
            } = &app.session.deck().shapes(256)?[0].kind
            else {
                panic!()
            };
            let run = &body.paragraphs[0].runs[0];
            assert_eq!(run.text, "Next");
            match run.hyperlink.as_ref().unwrap() {
                HyperlinkAction::External(link) => assert_eq!(link, url),
                HyperlinkAction::SlideJump {
                    target_slide_id, ..
                } => assert_eq!(*target_slide_id, 257),
                _ => panic!(),
            }
        }
        app.perform_action(InsertEllipse);
        key(&mut app, Char('a'), Mods::CONTROL);
        app.perform_action(InsertConnector);
        app.perform_action(InsertConnector);
        app.perform_action(InsertPicture);
        handle_event(&mut app, Event::Paste(picture.display().to_string()), AREA);
        key(&mut app, Enter, Mods::NONE);
        app.select_slide(257);
        app.perform_action(InsertChart);
        key(&mut app, Enter, Mods::NONE);
        assert!(app.toasts.is_empty(), "{:?}", app.toasts.current());
        let file = tmp.path().join("shapes.pptx");
        app.session.save_as(&file, Default::default())?;
        let deck = super::PptxDeck::open(file)?;
        let shapes = deck.shapes(256)?;
        assert!(
            matches!(shapes[2].kind,ShapeKind::Connector{start_cxn:Some((a,_)),end_cxn:Some((b,_)),..} if a==shapes[0].id && b==shapes[1].id)
        );
        assert!(matches!(
            shapes[3].kind,
            ShapeKind::Connector {
                start_cxn: None,
                end_cxn: None,
                ..
            }
        ));
        assert!(matches!(shapes[4].kind, ShapeKind::Picture { .. }));
        let chart = deck.charts(257)?.remove(0);
        let bytes = deck.package().read_part(&chart.workbook_part.unwrap())?;
        let wb = super::XlsxWorkbook::from_bytes(bytes, Default::default())?;
        assert_eq!(
            wb.get_cell("Sheet1", super::CellCoord::from_a1("B5").unwrap())?
                .value,
            super::CellValue::Number(7.)
        );
        Ok(())
    }

    #[test]
    fn compact_overflow_modal_focus_help_and_text_playback() -> anyhow::Result<()> {
        use StudioHit::*;
        let area = Rect::new(0, 0, 80, 24);
        for text in [true, false] {
            let mut app = StudioApp::blank(false, text)?;
            frame(&mut app, area);
            press(&mut app, RibbonOverflow);
            frame(&mut app, area);
            let labels = pptx_cli::studio::text_ui::popover_items(&app.frame_view(), &app.hits);
            let index = labels
                .iter()
                .position(|s| s == ActionId::ShapeGallery.label(false))
                .unwrap();
            press(&mut app, PopoverItem(index));
            assert_eq!(app.ui.active_popover, Some(RibbonPopover::ShapeGallery));
            frame(&mut app, area);
            press(&mut app, PopoverItem(3));
            assert!(app.ui.selected_shape_id.is_some());
            app.perform_action(ActionId::InsertPicture);
            handle_event(&mut app, Event::Paste("sample".into()), area);
            frame(&mut app, area);
            press(&mut app, ModalCard);
            assert!(matches!(&app.ui.edit_mode, EditMode::Dialog(d)
                if d.kind == pptx_cli::studio::dialogs::DialogKind::PictureDialog));
            key(&mut app, Esc, Mods::NONE);
            key(&mut app, Char('k'), Mods::CONTROL);
            handle_event(&mut app, Event::Paste("6".into()), area);
            frame(&mut app, area);
            press(&mut app, ModalInput);
            key(&mut app, Char('F'), Mods::SHIFT);
            assert!(matches!(&app.ui.edit_mode, EditMode::Palette(state) if state.query == "F6"));
            key(&mut app, Esc, Mods::NONE);
            key(&mut app, F(1), Mods::NONE);
            frame(&mut app, Rect::new(0, 0, 50, 14));
            key(&mut app, PageDown, Mods::NONE);
            assert!(app.ui.help_scroll > 0);
            key(&mut app, PageUp, Mods::NONE);
            assert_eq!(app.ui.help_scroll, 0);
            key(&mut app, Esc, Mods::NONE);
            key(&mut app, Char('h'), Mods::NONE);
            assert!(app.ui.slideshow.is_none());
            key(&mut app, Char('m'), Mods::ALT);
            app.perform_action(ActionId::EditTitle);
            handle_event(&mut app, Event::Paste("Live report".into()), area);
            key(&mut app, Enter, Mods::NONE);
            key(&mut app, F(5), Mods::SHIFT);
            assert_eq!(app.current_slide_index(), 1);
            let shown = frame(&mut app, area);
            if text {
                assert!(shown.contains("Live report"));
            }
            assert!(app.hits.is_empty());
            key(&mut app, Char('P'), Mods::NONE);
            assert!(app.ui.slideshow.as_ref().unwrap().presenter_hud);
            key(&mut app, Char('Q'), Mods::NONE);
            assert!(app.ui.slideshow.is_none());
        }
        Ok(())
    }

    #[test]
    fn real_master_navigation_scroll_and_focus_loss() -> anyhow::Result<()> {
        use MouseEventKind::{ScrollDown, ScrollUp};
        let mut app = StudioApp::new(
            super::DeckSession::open("tests/fixtures/deck_kr.pptx")?,
            true,
            false,
        );
        frame(&mut app, AREA);
        for _ in 0..8 {
            app.perform_action(ActionId::NewSlide);
        }
        let id = app.ui.selected_slide_id;
        assert!(app.session.deck().slides()[8]
            .layout_part
            .as_deref()
            .unwrap()
            .ends_with("slideLayout3.xml"));
        frame(&mut app, AREA);
        target(&app, StudioHit::FilmstripSlide(id));
        let scroll = app.ui.filmstrip_scroll;
        assert!(scroll > 0);
        let l = app.layout;
        mouse(&mut app, ScrollUp, l.left.x, l.left.y);
        assert_eq!(app.ui.filmstrip_scroll, scroll - 1);
        mouse(&mut app, ScrollDown, l.canvas.x, l.canvas.y);
        assert_eq!(app.current_slide_index(), 9);
        app.perform_action(ActionId::ZoomIn);
        frame(&mut app, AREA);
        let y = app.viewport.slide_rect_px[1];
        mouse(&mut app, ScrollDown, l.canvas.x, l.canvas.y);
        frame(&mut app, AREA);
        assert!(app.viewport.slide_rect_px[1] < y);
        assert_eq!(app.current_slide_index(), 9);
        app.perform_action(ActionId::EditNotes);
        handle_event(&mut app, Event::Paste("1\n2\n3\n4\n5\n6".into()), AREA);
        frame(&mut app, AREA);
        press(&mut app, StudioHit::NotesSave);
        mouse(&mut app, ScrollDown, l.notes.x, l.notes.y);
        assert_eq!(app.ui.notes_scroll, 1);
        app.perform_action(ActionId::ToggleReviewDrawer);
        for n in 0..8 {
            handle_event(&mut app, Event::Paste(format!("Comment {n}")), AREA);
            key(&mut app, Enter, Mods::NONE);
        }
        frame(&mut app, Rect::new(0, 0, 80, 20));
        let before = app.ui.filmstrip_scroll;
        let panel = app.layout.right_drawer_overlay.unwrap();
        mouse(&mut app, ScrollUp, panel.x, panel.y);
        mouse(&mut app, ScrollDown, panel.x, panel.y);
        assert!(app.right_drawer.as_ref().unwrap().scroll > 0);
        assert_eq!(app.ui.notes_scroll, 1);
        assert_eq!(app.ui.filmstrip_scroll, before);
        app.manip.drag = Some(pptx_cli::studio::DragKind::Move);
        app.manip.previews.insert(1, Default::default());
        app.manip.live_angle_deg = Some(30.);
        handle_event(&mut app, Event::FocusLost, AREA);
        assert!(
            app.manip.drag.is_none()
                && app.manip.live_angle_deg.is_none()
                && app.manip.previews.is_empty()
        );
        Ok(())
    }

    #[test]
    fn filmstrip_reorder_and_resize_notes() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        let first = app.current_slide_id().unwrap();
        key(&mut app, Char('m'), Mods::CONTROL);
        let second = app.current_slide_id().unwrap();
        capture(&mut app);
        let a = target(&app, StudioHit::FilmstripSlide(first));
        let b = target(&app, StudioHit::FilmstripSlide(second));
        mouse(&mut app, Press(Button), a.x, a.y);
        mouse(&mut app, Drag(Button), b.x, b.y);
        assert!(app
            .ui
            .drag_reorder
            .as_ref()
            .unwrap()
            .active_feedback()
            .is_some());
        assert_eq!(app.current_slide_index(), 0);
        mouse(&mut app, Release(Button), b.x, b.y);
        assert_eq!(app.session.deck().slides()[0].slide_id, second);
        assert_eq!(app.current_slide_id(), Some(first));
        assert_eq!(app.current_slide_index(), 1);
        let d = target(&app, StudioHit::NotesDivider);
        let rows = app.ui.notes_rows;
        mouse(&mut app, Press(Button), d.x, d.y);
        mouse(&mut app, Drag(Button), d.x, d.y - 3);
        assert_eq!(app.ui.notes_rows, rows + 3);
        mouse(&mut app, Release(Button), d.x, d.y - 3);
        assert!(app.ui.notes_drag.is_none());
        capture(&mut app);
        let field = target(&app, StudioHit::NotesArea);
        mouse(&mut app, Press(Button), field.x, field.y);
        assert!(matches!(
            app.ui.edit_mode,
            EditMode::InlineText { is_notes: true, .. }
        ));
        Ok(())
    }
}

const BIN: &str = env!("CARGO_BIN_EXE_pptx");
const KR: &[u8] = include_bytes!("fixtures/deck_kr.pptx");
fn cli(root: &Path, name: &str, args: Value) -> Value {
    let out = Command::new(BIN)
        .arg(name)
        .arg("--root")
        .arg(root)
        .args(["--json", "--args", &args.to_string()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{name}: {} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
fn call(root: &Path, name: &str, args: Value) -> Value {
    api::execute(
        &PathScope::new(Some(root)).unwrap(),
        name,
        &args,
        DEFAULT_MAX_OUTPUT_CHARS,
    )
    .unwrap()
    .structured_content
    .unwrap()
}
fn blank_dir() -> tempfile::TempDir {
    let d = tempdir().unwrap();
    call(d.path(), "new", json!({"path":"a.pptx"}));
    d
}

#[test]
fn cli_commands_and_korean_fixture() {
    Cli::command().debug_assert();
    let blank = Cli::command().try_get_matches_from(["pptx"]).unwrap();
    assert!(blank.subcommand().is_none() && !blank.contains_id("file"));
    let args = Cli::command()
        .try_get_matches_from([
            "pptx",
            "deck.pptx",
            "--ko",
            "--text-ui",
            "--protocol",
            "kitty",
        ])
        .unwrap();
    assert_eq!(args.get_one::<String>("file").unwrap(), "deck.pptx");
    assert_eq!(
        args.get_one::<ProtocolArg>("protocol"),
        Some(&ProtocolArg::Kitty)
    );
    assert!(args.get_flag("ko") && args.get_flag("text_ui"));
    let open = Cli::command()
        .try_get_matches_from(["pptx", "open", "deck.pptx"])
        .unwrap();
    let open = open.subcommand_matches("open").unwrap();
    assert_eq!(open.get_one::<String>("file").unwrap(), "deck.pptx");
    assert_eq!(
        open.get_one::<ProtocolArg>("protocol"),
        Some(&ProtocolArg::Auto)
    );
    let d = tempdir().unwrap();
    let root = d.path();
    fs::write(root.join("kr.pptx"), KR).unwrap();
    for args in [
        vec!["missing.pptx"],
        vec!["open", "missing.pptx", "--text-ui"],
    ] {
        let o = Command::new(BIN)
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(!o.status.success());
        assert!(String::from_utf8_lossy(&o.stderr).contains("file or parent directory not found"));
    }
    let info = Command::new(BIN)
        .args(["--json", "--root"])
        .arg(root)
        .args(["info", "kr.pptx"])
        .output()
        .unwrap();
    assert!(info.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&info.stdout).unwrap()["slide_count"],
        2
    );
    let request = |name| cli(root, name, json!({"path":"kr.pptx"}));
    assert_eq!(request("info")["slide_count"], 2);
    assert_eq!(request("outline")["slides"][1]["slide_id"], 257);
    assert!(request("get").to_string().contains("다음 분기 계획"));
    let audit = request("audit");
    assert_eq!(audit["checks_run"].as_array().unwrap().len(), 7);
    assert!(audit["checks_run"]
        .as_array()
        .unwrap()
        .contains(&json!("text_overflow")));
    cli(
        root,
        "text",
        json!({"path":"kr.pptx","action":"replace","find":"Q4","replace":"Q1","output_path":"copy.pptx"}),
    );
    assert!(cli(root, "get", json!({"path":"copy.pptx","slide_id":256}))
        .to_string()
        .contains("Q1"));
    assert_eq!(fs::read(root.join("kr.pptx")).unwrap(), KR);

    let o = Command::new(BIN)
        .current_dir(root)
        .args(["new", "a.pptx", "--json"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let run = |name, mut args: Value| {
        args["path"] = json!("a.pptx");
        cli(root, name, args)
    };
    run("slide", json!({"action":"add"}));
    run(
        "shape",
        json!({"action":"add","slide_id":256,"text":"hello"}),
    );
    run(
        "text",
        json!({"action":"set","slide_id":256,"shape_id":2,"text":"{{who}}"}),
    );
    run("fill", json!({"values":[{"key":"who","value":"발표"}]}));
    run(
        "notes",
        json!({"action":"set","slide_id":256,"text":"speaker"}),
    );
    run(
        "chart",
        json!({"action":"upsert","slide_id":256,"series":[{"name":"A","categories":["x"],"values":[3]}]}),
    );
    run(
        "edit",
        json!({"edits":[{"op":"slide","action":"reorder","slide_id":256,"index":1},{"op":"shape","action":"move","slide_id":256,"shape_id":2,"xfrm":{"off_x":400}}]}),
    );
    let page = run("get", json!({"slide_id":256}));
    let s = &page["slides"][0];
    assert_eq!(s["index"], 1);
    assert_eq!(s["notes"], "speaker");
    assert_eq!(s["shapes"][0]["text"], "발표");
    assert_eq!(s["shapes"][0]["xfrm"]["off_x"], 400);
    assert_eq!(s["shapes"][1]["kind"], "chart");
}

#[test]
fn get_reassembles_multibyte_fragments() {
    let d = blank_dir();
    let scope = PathScope::new(Some(d.path())).unwrap();
    fs::write(d.path().join("a.pptx"), KR).unwrap();
    let mut a = json!({"path":"a.pptx","slide_id":256});
    let want = call(d.path(), "get", a.clone());
    let mut encoded = String::new();
    loop {
        let result = api::execute(&scope, "get", &a, 164).unwrap();
        assert!(result.text.chars().count() <= 164);
        let page = result.structured_content.unwrap();
        encoded.push_str(page["fragment"].as_str().unwrap());
        if page["next_offset"].is_null() {
            break;
        }
        a["offset"] = page["next_offset"].clone();
        assert!(page["next_char_offset"].as_u64() > a["char_offset"].as_u64());
        a["char_offset"] = page["next_char_offset"].clone();
    }
    assert_eq!(
        serde_json::from_str::<Value>(&encoded).unwrap(),
        want["slides"][0]
    );
    let first = call(d.path(), "get", json!({"path":"a.pptx"}));
    let budget = first["slides"][0].to_string().chars().count() + 40;
    let paged = api::execute(&scope, "get", &json!({"path":"a.pptx"}), budget)
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(paged["next_offset"], 1);
    assert_eq!(paged["slides"], want["slides"]);
}

#[test]
fn chart_cache_and_embedded_sheet_change_together() {
    let d = blank_dir();
    let root = d.path();
    let chart = |mut a: Value| {
        a["path"] = json!("a.pptx");
        a["slide_id"] = json!(256);
        a["action"] = json!("upsert");
        call(root, "chart", a)
    };
    let read = || {
        let deck = PptxDeck::open(root.join("a.pptx")).unwrap();
        let c = deck.charts(256).unwrap().remove(0);
        let bytes = deck
            .package()
            .read_part(c.workbook_part.as_ref().unwrap())
            .unwrap();
        let wb = XlsxWorkbook::from_bytes(bytes.clone(), Default::default()).unwrap();
        let cell = |addr: &str| {
            wb.get_cell("Sheet1", CellCoord::from_a1(addr).unwrap())
                .unwrap()
                .value
        };
        assert_eq!(cell("A1"), CellValue::Empty);
        assert_eq!(cell("B1"), CellValue::Text(c.series[0].name.clone()));
        assert_eq!(
            cell("B2"),
            CellValue::Number(c.series[0].values[0].unwrap())
        );
        if !c.series[0].categories.is_empty() {
            assert_eq!(
                cell("A2"),
                CellValue::Text(c.series[0].categories[0].clone())
            )
        }
        (bytes, c, cell("C2"), cell("B3"), cell("A2"))
    };
    chart(
        json!({"kind":"line","xfrm":{"ext_cx":4100000,"off_y":8500},"series":[{"name":"A","categories":["봄","여름"],"values":[2.5,4]},{"name":"B","categories":["봄","여름"],"values":[6,7]}]}),
    );
    let (initial, c, second, tail, _) = read();
    assert_eq!(second, CellValue::Number(6.));
    assert_eq!(tail, CellValue::Number(4.));
    // Independent workbook content must survive a series update.
    let wb = XlsxWorkbook::from_bytes(initial.clone(), Default::default()).unwrap();
    let marker = CellCoord::from_a1("Z9").unwrap();
    let edit = bitefoundry_xlsx::XlsxEdit::Set {
        sheet_id: 1,
        coord: marker,
        value: bitefoundry_xlsx::EditValue::Text("keep".into()),
    };
    let (marked, _) = wb.apply_edits_bytes(&[edit], Default::default()).unwrap();
    let path = root.join("a.pptx");
    let deck = PptxDeck::open(&path).unwrap();
    let mut patch = bitefoundry_pptx::PackagePatch::default();
    patch.replace(c.workbook_part.as_ref().unwrap(), marked);
    fs::write(path, deck.save_patched_to_bytes(&patch).unwrap()).unwrap();
    let id = c.shape_id;
    chart(
        json!({"shape_id":id,"title":"Sales","series":[{"name":"C","categories":["winter"],"values":[42]}]}),
    );
    let (changed, c, second, tail, _) = read();
    assert_ne!(changed, initial);
    let wb = XlsxWorkbook::from_bytes(changed.clone(), Default::default()).unwrap();
    assert_eq!(
        wb.get_cell("Sheet1", marker).unwrap().value,
        CellValue::Text("keep".into())
    );
    assert_eq!(c.series[0].values, [Some(42.)]);
    assert_eq!(second, CellValue::Empty);
    assert_eq!(tail, CellValue::Empty);
    chart(json!({"shape_id":id,"title":"Renamed","xfrm":{"off_x":9000}}));
    let deck = PptxDeck::open(root.join("a.pptx")).unwrap();
    let bounds = deck.shapes(256).unwrap()[0].raw_xfrm.unwrap();
    assert_eq!(
        (bounds.off_x, bounds.off_y, bounds.ext_cx),
        (9000, 8500, 4100000)
    );
    let (title, c, ..) = read();
    assert_eq!(c.title.as_deref(), Some("Renamed"));
    assert_eq!(title, changed);
    chart(json!({"shape_id":id,"kind":"bar","style":4,"grouping":"clustered"}));
    assert_eq!(read().0, changed);
    chart(
        json!({"shape_id":id,"kind":"scatter","series":[{"name":"y","x_values":[1.5],"values":[9]}]}),
    );
    let (_, c, _, _, x) = read();
    assert_eq!(x, CellValue::Number(c.series[0].x_values[0].unwrap()));
    call(
        root,
        "chart",
        json!({"path":"a.pptx","action":"delete","slide_id":256,"shape_id":id}),
    );
    assert!(PptxDeck::open(root.join("a.pptx"))
        .unwrap()
        .charts(256)
        .unwrap()
        .is_empty());
}

#[test]
fn session_history_and_external_replacement() {
    let mut s = DeckSession::blank().unwrap();
    for i in 0..201 {
        assert!(s
            .apply_edits(
                &[PptxEdit::SetSlideHidden {
                    slide_id: 256,
                    hidden: i % 2 == 0
                }],
                &Default::default()
            )
            .unwrap());
    }
    for i in 0..200 {
        assert!(s.undo().unwrap());
        assert_eq!(s.deck().slides()[0].hidden, i % 2 == 1)
    }
    assert!(!s.undo().unwrap());
    for _ in 0..200 {
        assert!(s.redo().unwrap())
    }
    assert!(!s.redo().unwrap());
    let d = tempdir().unwrap();
    let path = d.path().join("s.pptx");
    s.save_as(&path, SaveOptions::default()).unwrap();
    assert!(!s.has_external_change().unwrap());
    s.save(Default::default()).unwrap();
    let original = fs::read(&path).unwrap();
    let mut other = original.clone();
    other[4] ^= 1;
    let mtime = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, other).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    assert!(s.has_external_change().unwrap());
    assert!(matches!(
        s.save(Default::default()),
        Err(OpsError::Conflict(_))
    ));
    fs::write(&path, KR).unwrap();
    s.reload().unwrap();
    assert_eq!(s.deck().slides().len(), 2);
    assert!(!s.undo().unwrap());
}

fn signed_macro_deck() -> Vec<u8> {
    let deck = PptxDeck::blank().unwrap();
    let mut w = WorkingParts::new(deck.package());
    w.ensure_rel(deck.main_part(), REL_VBA_PROJECT, "vbaProject.bin", false)
        .unwrap();
    w.ensure_ct_override(deck.main_part(), blank::PPTM_CT)
        .unwrap();
    w.ensure_ct_default("bin", "application/vnd.ms-office.vbaProject")
        .unwrap();
    w.stage("ppt/vbaProject.bin", vec![1, 2, 3]);
    w.ensure_rel(
        "",
        "http://schemas.openxmlformats.org/package/2006/relationships/digital-signature/origin",
        "_xmlsignatures/origin.sigs",
        false,
    )
    .unwrap();
    w.stage("_xmlsignatures/origin.sigs", vec![]);
    w.ensure_ct_override(
        "_xmlsignatures/origin.sigs",
        "application/vnd.openxmlformats-package.digital-signature-origin",
    )
    .unwrap();
    deck.save_patched_to_bytes(&w.into_patch_and_replay(false).unwrap().0)
        .unwrap()
}

#[test]
fn signed_source_and_hard_link_stay_intact_and_macro_loss_is_explicit() {
    let d = tempdir().unwrap();
    let src = d.path().join("signed.pptm");
    let link = d.path().join("link.pptm");
    let bytes = signed_macro_deck();
    fs::write(&src, &bytes).unwrap();
    fs::hard_link(&src, &link).unwrap();
    let mut s = DeckSession::open(&src).unwrap();
    let opts = SaveOptions {
        strip_signatures: true,
        ..Default::default()
    };
    assert!(s.deck().is_digitally_signed());
    assert!(s.save(opts.clone()).is_err());
    s.apply_edits(
        &[PptxEdit::SetSlideHidden {
            slide_id: 256,
            hidden: true,
        }],
        &EditOptions {
            strip_signatures: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(s.undo().unwrap() && s.deck().is_digitally_signed());
    assert!(s.redo().unwrap() && !s.deck().is_digitally_signed());
    for target in [&link, &src] {
        assert!(s
            .save_as(target, opts.clone())
            .unwrap_err()
            .to_string()
            .contains("different file"))
    }
    s.save_as(d.path().join("unsigned.pptm"), opts).unwrap();
    assert!(s.deck().has_vba_macros() && !s.deck().is_digitally_signed());
    let out = d.path().join("out.pptx");
    assert!(s.save_as(&out, Default::default()).is_err());
    assert!(!out.exists());
    s.save_as(
        &out,
        SaveOptions {
            allow_macro_loss: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!PptxDeck::open(out).unwrap().has_vba_macros());
    assert_eq!(fs::read(src).unwrap(), bytes);
}

#[test]
fn audit_shaped_overflow() {
    let d = blank_dir();
    let text = "A long line of text that wraps across many lines in a narrow box.";
    call(
        d.path(),
        "edit",
        json!({"path":"a.pptx","edits":[
            {"op":"shape","slide_id":256,"action":"add","size_pt":20,"text":text,"xfrm":{"ext_cx":900000,"ext_cy":200000}},
            {"op":"shape","slide_id":256,"action":"add","size_pt":20,"text":text,"xfrm":{"ext_cx":9000000,"ext_cy":3000000}}
        ]}),
    );
    let report = call(d.path(), "audit", json!({"path":"a.pptx"}));
    let ids: Vec<_> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["check"] == "text_overflow")
        .map(|f| f["shape_id"].clone())
        .collect();
    assert_eq!(ids, [json!(2)], "{report}");
}

#[test]
fn audit_structural_checks_and_wcag_thresholds() {
    let d = blank_dir();
    let root = d.path();
    let kr = PptxDeck::from_bytes(KR.to_vec(), Default::default()).unwrap();
    let part = kr
        .package()
        .entry_names()
        .iter()
        .find(|p| p.starts_with("ppt/media/"))
        .unwrap()
        .clone();
    fs::write(root.join("art"), kr.package().read_part(&part).unwrap()).unwrap();
    call(
        root,
        "edit",
        json!({"path":"a.pptx","edits":[
        {"op":"slide","action":"add"},
        {"op":"slide","action":"add"},
        {"op":"slide","slide_id":258,"action":"hidden","hidden":true},
        {"op":"slide","action":"background","slide_id":256,"fill":"FFFFFF"},
        {"op":"shape","slide_id":256,"action":"add","color":"888888","size_pt":17.9,"text":"{{name}}","xfrm":{"off_x":-2}},
        {"op":"shape","slide_id":256,"action":"add","fill":"FFFFFF","color":"888888","size_pt":18,"text":"large"},
        {"op":"shape","slide_id":256,"action":"add","fill":"FFFFFF","color":"888888","size_pt":14,"bold":true,"text":"bold"},
        {"op":"shape","slide_id":256,"action":"picture","picture_path":"art","xfrm":{"off_x":-100,"ext_cx":12200000,"ext_cy":6860000}},
        {"op":"notes","slide_id":256,"action":"set","text":"<TODO>"}
        ]}),
    );
    let report = SlideAudit::run(&PptxDeck::open(root.join("a.pptx")).unwrap()).unwrap();
    let checks = [
        "missing_alt",
        "unreplaced_token",
        "empty_slide",
        "missing_notes",
        "shape_off_slide",
        "low_contrast",
    ];
    assert_eq!(
        report.checks_run,
        [checks.as_slice(), &["text_overflow"]].concat()
    );
    assert!(!report.findings.iter().any(|f| f.check == "text_overflow"));
    for check in checks {
        assert!(
            report.findings.iter().any(|f| f.check == check),
            "{report:?}"
        )
    }
    assert_eq!(report.summary.info, 1);
    assert_eq!(report.findings.len(), 7, "{report:?}");
    assert!(report.findings.iter().all(|f| f.slide_id != 258));
    let contrast = report
        .findings
        .iter()
        .find(|f| f.check == "low_contrast")
        .unwrap();
    assert_eq!(contrast.shape_id, Some(2));
    assert!((contrast.contrast_ratio.unwrap() - 3.5448862152994005).abs() < 1e-12);
}

#[test]
fn edit_actions_use_current_state_and_rollback_on_error() {
    let d = blank_dir();
    let root = d.path();
    let apply = |edits: Value| call(root, "edit", json!({"path":"a.pptx","edits":edits}));
    let scope = PathScope::new(Some(root)).unwrap();
    let bytes = fs::read(root.join("a.pptx")).unwrap();
    let edits = json!([{"op":"shape","action":"add","slide_id":256,"text":"keep"},{"op":"slide","action":"delete","slide_id":256}]);
    let result = api::execute(
        &scope,
        "edit",
        &json!({"path":"a.pptx","edits":edits}),
        32000,
    );
    assert!(result.unwrap_err().to_string().contains("confirm"));
    assert_eq!(bytes, fs::read(root.join("a.pptx")).unwrap());
    apply(json!([
    {"op":"slide","action":"add"},
    {"op":"slide","action":"delete","slide_id":257},
    {"op":"shape","action":"add","slide_id":256,"text":"one"},
    {"op":"shape","action":"update","slide_id":256,"shape_id":2,"name":"Label"},
    {"op":"shape","action":"add","slide_id":256,"text":"two","xfrm":{"off_x":3200000}},
    {"op":"shape","action":"z-order","slide_id":256,"shape_id":3,"index":0},
    {"op":"shape","action":"group","slide_id":256,"shape_ids":[2,3]},
    {"op":"shape","action":"ungroup","slide_id":256,"shape_id":4},
    {"op":"shape","action":"connector","slide_id":256,"start_id":2,"end_id":3},
    {"op":"shape","action":"delete","slide_id":256,"shape_id":4},
    {"op":"text","action":"hyperlink","slide_id":256,"shape_id":2,"url":"https://example.org"},
    {"op":"notes","action":"set","slide_id":256,"text":"note"},
    {"op":"notes","action":"clear","slide_id":256},
    {"op":"slide","action":"layout","slide_id":256,"layout_part":"ppt/slideLayouts/slideLayout1.xml"},
    {"op":"slide","action":"transition","slide_id":256,"transition":{"kind":"fade","duration_ms":200}},
    {"op":"slide","action":"duplicate","slide_id":256},
    {"op":"slide","action":"delete","slide_id":256,"confirm":true}
    ]));
    let copy = call(root, "get", json!({"path":"a.pptx"}));
    assert_eq!(copy["slides"][0]["slide_id"], 257);
    assert!(copy.to_string().contains("Label"));
}

fn tool(name: &str, args: Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})
}
/// The MCP call for a CLI or HTTP operation and its flat arguments.
fn rpc(name: &str, args: Value) -> Value {
    let (name, args) = common::mcp_call(name, &args);
    tool(&name, args)
}
fn stdio(root: &Path, ro: bool, msg: &Value) -> Value {
    stdio_with(root, if ro { &["--read-only"] } else { &[] }, msg)
}
fn stdio_with(root: &Path, flags: &[&str], msg: &Value) -> Value {
    let mut child = Command::new(BIN)
        .arg("mcp")
        .arg("--root")
        .arg(root)
        .args(flags)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{msg}").unwrap();
    let o = child.wait_with_output().unwrap();
    assert!(o.status.success(), "{o:?}");
    serde_json::from_slice(&o.stdout).unwrap()
}
async fn http(app: &Router, path: &str, body: Option<Value>) -> (u16, Value) {
    let req = Request::builder()
        .method(if body.is_some() { "POST" } else { "GET" })
        .uri(path)
        .header("host", "127.0.0.1:8080")
        .header("content-type", "application/json")
        .body(Body::from(body.map(|v| v.to_string()).unwrap_or_default()))
        .unwrap();
    let r = app.clone().oneshot(req).await.unwrap();
    let status = r.status().as_u16();
    let bytes = r.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}
async fn mcp_both(root: &Path, app: &Router, ro: bool, msg: Value) -> Value {
    let (status, reply) = http(app, "/mcp", Some(msg.clone())).await;
    assert_eq!(status, 200, "{reply}");
    let std = stdio(root, ro, &msg);
    assert_eq!(
        std["result"]["isError"], reply["result"]["isError"],
        "{std} {reply}"
    );
    if std["result"]["isError"] != true {
        assert_eq!(std, reply)
    }
    reply
}

#[tokio::test]
async fn read_only_http_streamable_and_stdio() {
    let d = blank_dir();
    let root = d.path();
    let app = serve::router(PathScope::new(Some(root)).unwrap(), true);
    let list = mcp_both(
        root,
        &app,
        true,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
    )
    .await;
    let tools = list["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|t| t["name"].clone()).collect();
    assert_eq!(names, ["pptx_help", "pptx_get", "pptx_inspect"]);
    for t in api::TOOLS.iter() {
        let name = t.name.strip_prefix("pptx_").unwrap();
        let route = format!("/api/{name}");
        let path = if t.name == "pptx_search" {
            "."
        } else {
            "a.pptx"
        };
        let mut args = json!({"path":path});
        let extra = match t.name.as_str() {
            "pptx_find" | "pptx_search" => {
                args["query"] = json!("example");
                "&query=example"
            }
            "pptx_slide-preview" => {
                args["slide_id"] = json!(256);
                "&slide_id=256"
            }
            _ => "",
        };
        let msg = rpc(name, args.clone());
        let listed = names.contains(&msg["params"]["name"]);
        assert_eq!(listed, t.is_read_only(), "{name}");
        let reply = mcp_both(root, &app, true, msg).await;
        if t.is_read_only() {
            let (status, result) = http(&app, &format!("{route}?path={path}{extra}"), None).await;
            assert_eq!(status, 200, "{}: {result}", t.name);
            assert_eq!(reply["result"]["structuredContent"], result, "{}", t.name);
        } else {
            assert_eq!(http(&app, &route, Some(args)).await.0, 403);
            assert_eq!(reply["result"]["isError"], true);
            assert!(reply.to_string().contains("read-only"));
        }
    }
}

#[tokio::test]
async fn scoped_paths_nested_keys_and_confirmation_across_transports() {
    let d = blank_dir();
    let root = d.path();
    let app = serve::router(PathScope::new(Some(root)).unwrap(), false);
    let list = mcp_both(
        root,
        &app,
        false,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
    )
    .await;
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 7);
    let outside = tempdir().unwrap();
    let raw = outside.path().join("new/f.pptx");
    let invalid = [
        ("new", json!({"path":raw}), 403),
        ("get", json!({"path":"../file.pptx"}), 403),
        (
            "slide",
            json!({"path":"a.pptx","action":"add","output_path":raw}),
            403,
        ),
        (
            "shape",
            json!({"path":"a.pptx","action":"picture","slide_id":256,"picture_path":raw}),
            403,
        ),
        (
            "shape",
            json!({"path":"a.pptx","action":"add","slide_id":256,"xfrm":{"what":0}}),
            400,
        ),
        (
            "edit",
            json!({"path":"a.pptx","edits":[{"op":"slide","action":"add","output_path":"surprise.pptx"}]}),
            400,
        ),
        (
            "edit",
            json!({"path":"a.pptx","edits":[{"op":"chart","action":"upsert","slide_id":256,"series":[{"name":"n","values":[],"bad":true}]}]}),
            400,
        ),
        (
            "edit",
            json!({"path":"a.pptx","edits":[{"op":"slide","action":"add","rows":[["x"]]}]}),
            400,
        ),
        (
            "edit",
            json!({"path":"a.pptx","edits":[{"op":"shape","action":"add","slide_id":256,"xfrm":{"what":0}}]}),
            400,
        ),
    ];
    for (name, args, code) in invalid {
        let (status, error) = http(&app, &format!("/api/{name}"), Some(args.clone())).await;
        assert_eq!(status, code, "{error}");
        let reply = mcp_both(root, &app, false, rpc(name, args)).await;
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        for err in [error, reply] {
            assert!(!err
                .to_string()
                .contains(outside.path().file_name().unwrap().to_str().unwrap()))
        }
    }
    let add = json!({"path":"a.pptx","action":"add","slide_id":256,"text":"keep"});
    assert_eq!(http(&app, "/api/shape", Some(add)).await.0, 200);
    let mut delete = json!({"path":"a.pptx","slide_id":256,"action":"delete"});
    let batch = json!({"path":"a.pptx","edits":[{"op":"slide","slide_id":256,"action":"delete"}]});
    for (name, args) in [("slide", delete.clone()), ("edit", batch.clone())] {
        let (status, error) = http(&app, &format!("/api/{name}"), Some(args.clone())).await;
        assert_eq!(status, 400);
        assert!(error.to_string().contains("confirm"));
        let reply = mcp_both(root, &app, false, rpc(name, args)).await;
        assert_eq!(reply["result"]["isError"], true);
        assert!(reply.to_string().contains("confirm"));
    }
    delete["confirm"] = json!(true);
    let saved = stdio(root, false, &rpc("slide", delete));
    assert_eq!(
        saved["result"]["structuredContent"]["slide_count"], 0,
        "{saved}"
    );
    assert!(!raw.exists());
}

#[tokio::test]
async fn markdown_export_and_index_search_across_transports() -> anyhow::Result<()> {
    use common::{Client, Transport::*};
    if !common::isolated_index("markdown_export_and_index_search_across_transports")? {
        return Ok(());
    }
    for transport in [Cli, Http, Stream, StdioMcp] {
        let dir = blank_dir();
        let api = Client::new(dir.path(), transport, false);
        let imported = api
            .run(
                "import-markdown",
                json!({"markdown":"## Outlook\nRevenue forecast\n> Check totals"}),
            )
            .await;
        assert_eq!(imported["slide_count"], 1);
        let result = api
            .run(
                "export",
                json!({"format":"markdown","output_path":"out.md"}),
            )
            .await;
        let script = fs::read_to_string(dir.path().join("out.md"))?;
        assert_eq!(result["markdown"], script);
        assert!(script.contains("Revenue forecast") && script.contains("Check totals"));
        api.reject(
            "export",
            json!({"format":"markdown","output_path":"out.md"}),
            "exist",
        )
        .await;
        let stats = api.run("index", json!({"path":"."})).await;
        assert_eq!(stats["added"], 1);
        assert_eq!(stats["errors"], 0);
        let hits = Client::new(dir.path(), transport, true)
            .run("search", json!({"path":".","query":"forecast"}))
            .await;
        assert_eq!(hits["total"], 1);
        assert_eq!(hits["hits"][0]["slide_id"], 257);
        assert_eq!(hits["hits"][0]["file_name"], "a.pptx");
    }
    Ok(())
}

#[test]
fn update_styles_connector_and_table_preserves_existing_content() -> anyhow::Result<()> {
    use bitefoundry_pptx::{ColorSpec, FillSpec, ShapeKind};
    let dir = blank_dir();
    call(
        dir.path(),
        "edit",
        json!({"path":"a.pptx","edits":[
            {"op":"shape","action":"add","slide_id":256,"text":"first\nsecond"},
            {"op":"shape","action":"update","slide_id":256,"shape_id":2,"bold":true,"color":"112233","size_pt":27},
            {"op":"shape","action":"add","slide_id":256,"text":"end"},
            {"op":"shape","action":"connector","slide_id":256,"start_id":2,"end_id":3,"start_site":1,"end_site":2},
            {"op":"shape","action":"update","slide_id":256,"shape_id":4,"color":"112233"},
            {"op":"table","slide_id":256,"rows":[["x"]],"xfrm":{"off_x":123,"ext_cx":8000000,"ext_cy":2000000}},
            {"op":"table","slide_id":256,"shape_id":5,"rows":[["a","b"],["c","d"]],"xfrm":{"off_y":987}}
        ]}),
    );
    let deck = PptxDeck::open(dir.path().join("a.pptx"))?;
    let shapes = deck.shapes(256)?;
    let color = FillSpec::Solid(ColorSpec::Srgb([17, 34, 51], vec![]));
    let ShapeKind::Shape {
        text: Some(text), ..
    } = &shapes[0].kind
    else {
        panic!()
    };
    assert_eq!(text.paragraphs.len(), 2);
    for (p, expected) in text.paragraphs.iter().zip(["first", "second"]) {
        let r = &p.runs[0];
        assert_eq!(r.text, expected);
        assert_eq!(r.style.fill.as_ref(), Some(&color));
        assert_eq!((r.style.size_100pt, r.style.bold), (Some(2700), Some(true)));
    }
    let ShapeKind::Connector {
        line: Some(line),
        start_cxn,
        end_cxn,
        ..
    } = &shapes[2].kind
    else {
        panic!()
    };
    assert_eq!(line.fill, color);
    assert_eq!((*start_cxn, *end_cxn), (Some((2, 1)), Some((3, 2))));
    let t = shapes[3].raw_xfrm.unwrap();
    assert_eq!(
        (t.off_x, t.off_y, t.ext_cx, t.ext_cy),
        (123, 987, 8000000, 2000000)
    );
    let tables = deck.tables(256)?;
    assert_eq!(tables[0].1.cols_emu, [4000000, 4000000]);
    assert!(tables[0].1.rows.iter().all(|r| r.height_emu == 1000000));
    Ok(())
}

#[test]
fn compact_write_result_and_outline_pages() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let scope = PathScope::new(Some(dir.path()))?;
    let args = json!({"path":"budget.pptx"});
    let compact = json!({"ok":true,"truncated":true});
    let min = compact.to_string().len();
    assert!(api::execute(&scope, "new", &args, min - 1).is_err());
    assert!(!dir.path().join("budget.pptx").exists());
    let out = api::execute(&scope, "new", &args, min)?;
    assert_eq!(out.structured_content, Some(compact));
    assert_eq!(out.text.len(), min);
    api::execute(
        &scope,
        "slide",
        &json!({"path":"budget.pptx","action":"add"}),
        100,
    )?;
    let slides = api::execute(&scope, "outline", &args, 10000)?
        .structured_content
        .unwrap()["slides"]
        .clone();
    let limit = json!({"slides":[slides[0]],"truncated":true})
        .to_string()
        .chars()
        .count();
    let page = api::execute(&scope, "outline", &args, limit)?
        .structured_content
        .unwrap();
    assert_eq!(page, json!({"slides":[slides[0]],"truncated":true}));
    let next = api::execute(
        &scope,
        "outline",
        &json!({"path":"budget.pptx","offset":1}),
        10000,
    )?
    .structured_content
    .unwrap();
    assert_eq!(next["slides"], json!([slides[1]]));
    let error = api::execute(
        &scope,
        "export",
        &json!({"path":"budget.pptx","format":"markdown"}),
        min,
    )
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("raise --max-output-chars or pass output_path"));
    Ok(())
}

#[test]
fn mcp_tool_safety_annotations() {
    use api::schemas::{Method, SPECS};
    let mut destructive = 0;
    assert_eq!(api::TOOLS.len(), SPECS.len());
    for (spec, tool) in SPECS.iter().zip(api::TOOLS.iter()) {
        let name = tool.name.as_str();
        assert_eq!(name, format!("pptx_{}", spec.name));
        assert_eq!(tool.is_read_only(), spec.method == Method::Read, "{name}");
        assert_eq!(
            tool.annotations.destructive_hint,
            spec.method == Method::Write && !matches!(name, "pptx_new" | "pptx_index"),
            "{name}"
        );
        assert_eq!(
            tool.requires_confirm,
            matches!(name, "pptx_sanitize" | "pptx_print"),
            "{name}"
        );
        destructive += usize::from(tool.annotations.destructive_hint);
    }
    assert_eq!(destructive, 22);
}

#[test]
fn batch_validation_preserves_op_errors_and_optional_table_action() {
    let schema = &api::TOOLS
        .iter()
        .find(|t| t.name == "pptx_edit")
        .unwrap()
        .input_schema;
    let validate = |edits: Value| {
        api::schemas::validate("edit", &json!({"path":"a.pptx","edits":edits}), schema)
    };
    for (edits, error) in [
        (json!([]), "invalid edits"),
        (json!([{}]), "unknown or non-internal edit op"),
        (json!([{"op":"print"}]), "unknown or non-internal edit op"),
        (
            json!([{"op":"slide","action":"add","rows":[]}]),
            "unknown field rows",
        ),
        (
            json!([{"op":"notes","action":"clear"}]),
            "missing \"slide_id\"",
        ),
        (
            json!([{"op":"notes","slide_id":256,"action":"add"}]),
            "invalid action (expected one of: set, clear)",
        ),
        (
            json!([{"op":"chart","slide_id":256,"action":"upsert","series":[{"name":"n","values":[],"bad":true}]}]),
            "unknown field bad",
        ),
        (
            json!([{"op":"shape","slide_id":256,"action":"add","xfrm":{"what":0}}]),
            "unknown field what",
        ),
    ] {
        assert_eq!(validate(edits).unwrap_err().to_string(), error);
    }
    validate(json!([{"op":"table","slide_id":256,"rows":[["x"]]}])).unwrap();
}

#[test]
fn strict_schemas_and_token_budgets() {
    fn strict(v: &Value) {
        if v["type"] == "object" {
            validate_schema_additional_properties(v).unwrap()
        }
        match v {
            Value::Object(o) => o.values().for_each(strict),
            Value::Array(a) => a.iter().for_each(strict),
            _ => {}
        }
    }
    use api::schemas::{Method, SPECS};
    assert_eq!(SPECS.len(), 37);
    assert_eq!(
        SPECS.iter().filter(|s| s.method == Method::Read).count(),
        13
    );
    assert_eq!(
        SPECS.iter().filter(|s| s.method == Method::Write).count(),
        24
    );
    let schema =
        |name: &str| &api::TOOLS[SPECS.iter().position(|s| s.name == name).unwrap()].input_schema;
    let edits = &schema("edit")["properties"]["edits"];
    assert_eq!(edits["minItems"], 1);
    let item = &edits["items"];
    assert_eq!(item["required"], json!(["op"]));
    assert_eq!(item["additionalProperties"], false);
    let props = &item["properties"];
    let ops = props["op"]["enum"].as_array().unwrap();
    assert_eq!(ops.len(), 18);
    let excluded = ["print", "export", "index", "sanitize", "new", "edit"];
    let expected: Vec<_> = SPECS
        .iter()
        .filter(|s| s.method == Method::Write && !excluded.contains(&s.name))
        .map(|s| s.name)
        .collect();
    assert_eq!(ops, &expected);
    for (name, key) in [
        ("picture", "crop"),
        ("shape", "xfrm"),
        ("slide", "transition"),
        ("chart", "series"),
        ("fill", "values"),
    ] {
        assert_eq!(props[key], schema(name)["properties"][key]);
        let nested = props[key].get("items").unwrap_or(&props[key]);
        assert_eq!(nested["additionalProperties"], false);
    }
    for name in ["print", "slide", "sanitize"] {
        let spec = SPECS.iter().find(|s| s.name == name).unwrap();
        assert!(spec.description.contains("confirm=true"));
        assert_eq!(schema(name)["properties"]["confirm"]["type"], "boolean");
    }
    for tool in api::TOOLS.iter() {
        assert_eq!(tool.input_schema["type"], "object");
        strict(&tool.input_schema)
    }
    for (ro, count, chars, max) in [(false, 7, 6500, 2000), (true, 3, 2400, 750)] {
        let tools = tool_catalog(&TOOLS, ro);
        assert_eq!(tools.len(), count);
        let catalog = json!({"tools":tools}).to_string();
        println!("catalog {count}: {} chars", catalog.chars().count());
        assert!(catalog.chars().count() <= chars);
        if let Ok(py) = std::env::var("PPTX_TEST_TIKTOKEN_PYTHON") {
            let count_tokens = "import sys, tiktoken
catalog = sys.stdin.buffer.read().decode('utf8')
print(len(tiktoken.get_encoding('o200k_base').encode(catalog)))";
            let mut child = Command::new(py)
                .args(["-c", count_tokens])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(catalog.as_bytes())
                .unwrap();
            let o = child.wait_with_output().unwrap();
            assert!(o.status.success());
            let tokens = String::from_utf8(o.stdout)
                .unwrap()
                .trim()
                .parse::<usize>()
                .unwrap();
            println!("catalog {count}: {tokens} o200k_base tokens");
            assert!(tokens <= max)
        }
    }
}

#[test]
fn links_outside_root_are_rejected_even_for_missing_outputs() {
    let root = blank_dir();
    let outside = blank_dir();
    let link = root.path().join("redirect");
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path(), &link).unwrap();
    #[cfg(windows)]
    {
        // Directory junctions exercise reparse points without requiring elevation.
        let status=Command::new("powershell.exe").args(["-NoProfile","-NonInteractive","-Command","New-Item -ItemType Junction -Path $env:PPTX_LINK -Target $env:PPTX_DEST | Out-Null; if (!$?) { exit 1 }"])
 .env("PPTX_LINK",&link).env("PPTX_DEST",outside.path()).status().unwrap();
        assert!(status.success());
    }
    let scope = PathScope::new(Some(root.path())).unwrap();
    assert!(scope
        .resolve("missing/f.pptx")
        .unwrap()
        .starts_with(root.path().canonicalize().unwrap()));
    for raw in [
        "redirect/a.pptx",
        "redirect/sub/new.pptx",
        "redirect/../a.pptx",
    ] {
        assert!(
            matches!(scope.resolve(raw), Err(OpsError::Forbidden(_))),
            "{raw}"
        );
    }
    let result = api::execute(&scope, "new", &json!({"path":"redirect/copy.pptx"}), 32000);
    assert!(matches!(result, Err(OpsError::Forbidden(_))));
    assert!(!outside.path().join("copy.pptx").exists());
}

#[tokio::test]
async fn confirmed_batch_and_budgeted_reads_cross_transports() {
    let d = blank_dir();
    let root = d.path();
    fs::write(root.join("a.pptx"), KR).unwrap();
    let app = serve::router_with_budget(PathScope::new(Some(root)).unwrap(), false, 200);
    let args = json!({"path":"a.pptx","slide_id":256});
    let (_, rest) = http(&app, "/api/get", Some(args.clone())).await;
    let (status, r) = http(&app, "/mcp", Some(rpc("get", args))).await;
    assert_eq!(status, 200);
    assert_eq!(r["result"]["structuredContent"], rest);
    assert!(rest["next_char_offset"].is_number() && rest.to_string().chars().count() <= 200);
    let batch = json!({"path":"a.pptx","confirm":true,"edits":[{"op":"slide","action":"delete","slide_id":256}]});
    let (_, r) = http(&app, "/mcp", Some(rpc("edit", batch))).await;
    assert_eq!(r["result"]["structuredContent"]["slide_count"], 1, "{r}");
    assert_eq!(
        PptxDeck::open(root.join("a.pptx")).unwrap().slides()[0].slide_id,
        257
    );
}

#[test]
fn audit_finds_table_tokens_and_missing_alt() {
    use bitefoundry_pptx::{
        FillSpec, TableCell, TableData, TableRow, TextBody, TextParagraph, TextRun,
    };
    let mut session = DeckSession::blank().unwrap();
    let text = TextBody {
        paragraphs: vec![TextParagraph {
            runs: ["TO", "DO: complete"]
                .map(|t| TextRun {
                    text: t.into(),
                    ..Default::default()
                })
                .into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let cell = TableCell {
        grid_span: 1,
        row_span: 1,
        h_merge: false,
        v_merge: false,
        text,
        fill: FillSpec::None,
        borders: Default::default(),
        ..Default::default()
    };
    let table = TableData {
        rows: vec![TableRow {
            height_emu: 500000,
            cells: vec![cell],
        }],
        cols_emu: vec![3000000],
        ..Default::default()
    };
    session
        .apply_edits(
            &[PptxEdit::SetTable {
                slide_id: 256,
                shape_id: None,
                xfrm: None,
                table,
            }],
            &Default::default(),
        )
        .unwrap();
    let report = SlideAudit::run(session.deck()).unwrap();
    let names: Vec<_> = report.findings.iter().map(|f| f.check).collect();
    assert_eq!(names, ["missing_alt", "unreplaced_token", "missing_notes"]);
}

#[test]
fn mcp_schemas_and_annotations_are_portable() {
    assert_mcp_schema_portable(&TOOLS, &CATALOG);
    assert_tool_annotations_contract(
        &TOOLS,
        &[
            ("pptx_help", true, false, Some(true), false),
            ("pptx_get", true, false, Some(true), false),
            ("pptx_inspect", true, false, Some(true), false),
            ("pptx_new", false, false, Some(false), false),
            ("pptx_edit", false, true, Some(false), false),
            ("pptx_export", false, true, Some(false), false),
            ("pptx_print", false, true, Some(false), true),
        ],
    );
    for spec in CATALOG.specs() {
        validate_schema_additional_properties(&spec.root_requirements).unwrap();
        validate_schema_additional_properties(&spec.params_schema).unwrap();
    }
}

/// Every operation is one of the 7 tools or a catalog op, and keeps each of its fields.
#[test]
fn mcp_maps_all_operations_without_losing_fields() {
    use api::schemas::{fields, SPECS};
    use std::collections::BTreeSet;
    let keys = |schema: &Value| -> BTreeSet<String> {
        let props = schema["properties"].as_object().unwrap();
        props.keys().cloned().collect()
    };
    let published = |name: &str| {
        let tool = TOOLS.iter().find(|t| t.name == format!("pptx_{name}"));
        keys(&tool.unwrap().input_schema)
    };
    let mut ops = BTreeSet::new();
    for spec in SPECS {
        let mut want: BTreeSet<_> = fields(spec)
            .map(|f| f.trim_end_matches('?').replace('-', "_"))
            .collect();
        let mut rename = |from: &str, to: &str| {
            assert!(want.remove(from));
            want.insert(to.into());
        };
        let have = match spec.name {
            "get" | "export" | "print" => published(spec.name),
            "new" => {
                rename("path", "output_path");
                published("new")
            }
            "edit" => {
                rename("edits", "ops");
                published("edit")
            }
            name => {
                match name {
                    "search" | "index" => rename("path", "dir"),
                    "fill" => rename("values", "vars"),
                    _ => {}
                }
                want.remove("action");
                let op = name.replace('-', "_");
                let specs = CATALOG.find(&op, None);
                let actions: Vec<_> = (specs.iter())
                    .filter_map(|s| s.action.as_ref().map(|a| a.replace('_', "-")))
                    .collect();
                let old: BTreeSet<_> = spec.actions.split_whitespace().collect();
                assert_eq!(actions.iter().map(|a| &**a).collect::<BTreeSet<_>>(), old);
                ops.insert(op);
                specs
                    .iter()
                    .flat_map(|s| [&s.root_requirements, &s.params_schema])
                    .flat_map(keys)
                    .collect()
            }
        };
        let lost: Vec<_> = want.difference(&have).collect();
        assert!(lost.is_empty(), "{}: {lost:?}", spec.name);
    }
    // Only MCP has these: `diff` is a package command on the CLI, the others talk to a Studio.
    ops.extend(["diff", "selection", "goto"].map(String::from));
    // Package-level ops: the batch ones have no operation of their own.
    ops.extend(["raw", "validate", "raw_set", "add_part"].map(String::from));
    let listed: BTreeSet<_> = CATALOG.specs().iter().map(|s| s.op.clone()).collect();
    assert_eq!(listed, ops);
    let reads = CATALOG
        .specs()
        .iter()
        .filter(|s| s.mode == OpMode::ReadOnly);
    assert_eq!(reads.count(), 16);
}

#[tokio::test]
async fn mcp_help_instructions_and_strict_arguments() {
    let d = blank_dir();
    let root = d.path();
    let app = serve::router(PathScope::new(Some(root)).unwrap(), false);
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}});
    let reply = mcp_both(root, &app, false, init).await;
    let text = reply["result"]["instructions"].as_str().unwrap();
    assert!(text.contains("pptx_help"), "{reply}");

    let call = |name: &str, args: Value| mcp_both(root, &app, false, tool(name, args));
    let overview = call("pptx_help", json!({})).await;
    let body = &overview["result"]["structuredContent"];
    assert!(body["categories"]["slides"].is_array(), "{overview}");
    let one = call("pptx_help", json!({"op":"shape","action":"z_order"})).await;
    let spec = &one["result"]["structuredContent"]["specs"][0];
    assert_eq!(
        spec["params_schema"]["required"],
        json!(["slide_id", "shape_id", "index"])
    );
    for op in CATALOG.specs() {
        let reply = CATALOG.help(Some(&op.op), None);
        assert!(!reply.is_error && reply.text.chars().count() <= DEFAULT_MAX_OUTPUT_CHARS);
    }
    let diff = json!({"op":"diff","path":"a.pptx","params":{"other":"a.pptx"}});
    let diff = call("pptx_inspect", diff).await;
    assert_eq!(diff["result"]["isError"], false, "{diff}");
    for (name, args, reason) in [
        ("pptx_new", json!({"path":"b.pptx"}), "output_path"),
        (
            "pptx_new",
            json!({"output_path":"b.pptx","template":"a"}),
            "unknown field template",
        ),
        (
            "pptx_new",
            json!({"output_path":"a.pptx"}),
            "output already exists",
        ),
        ("pptx_help", json!({"op":"z-order"}), "valid ops"),
        (
            "pptx_inspect",
            json!({"op":"info"}),
            "missing required key 'path'",
        ),
        (
            "pptx_inspect",
            json!({"op":"index","dir":"."}),
            "call pptx_edit",
        ),
        (
            "pptx_inspect",
            json!({"op":"find","path":"a.pptx","params":{"query":""}}),
            "empty query",
        ),
        (
            "pptx_edit",
            json!({"path":"a.pptx","ops":[{"op":"info"}]}),
            "call pptx_inspect",
        ),
        (
            "pptx_edit",
            json!({"path":"a.pptx","ops":[]}),
            "non-empty array",
        ),
        (
            "pptx_export",
            json!({"path":"a.pptx","format":"png","output_path":"x","columns":2}),
            "unknown field columns",
        ),
        ("pptx_print", json!({"path":"a.pptx"}), "confirm"),
    ] {
        let reply = call(name, args).await;
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        assert!(reply.to_string().contains(reason), "{reason}: {reply}");
    }
    assert!(!root.join("b.pptx").exists());
}

#[tokio::test]
async fn mcp_edit_reports_the_failing_op_and_leaves_the_file_unchanged() {
    let d = blank_dir();
    let root = d.path();
    let app = serve::router(PathScope::new(Some(root)).unwrap(), false);
    let call = |args: Value| mcp_both(root, &app, false, tool("pptx_edit", args));
    let add = json!({"op":"shape","action":"add","params":{"slide_id":256,"text":"keep"}});
    let bytes = fs::read(root.join("a.pptx")).unwrap();
    for (ops, code, at, reason) in [
        // Fails in the engine, after the first op was applied in memory.
        (
            json!([add, {"op":"shape","action":"delete","params":{"slide_id":256,"shape_id":99}}]),
            "op_failed",
            1,
            "",
        ),
        (
            json!([add, add, {"op":"slide","action":"delete","params":{"slide_id":256}}]),
            "op_failed",
            2,
            "confirm",
        ),
        (
            json!([add, {"op":"notes","action":"set","params":{"slide_id":256}}]),
            "invalid_params",
            1,
            "text",
        ),
        (
            json!([add, {"op":"slide","action":"hidden","params":{"slide_id":4294967296u64,"hidden":true}}]),
            "invalid_params",
            1,
            "slide_id",
        ),
        (
            json!([add, {"op":"sanitize","params":{"notes":true,"confirm":true}}]),
            "invalid_params",
            1,
            "only item",
        ),
        (
            json!([{"op":"sanitize","params":{"notes":true}}]),
            "invalid_params",
            0,
            "confirm",
        ),
        (
            json!([{"op":"import_markdown","params":{"markdown":"## A","markdown_path":"a.md"}}]),
            "invalid_params",
            0,
            "exactly one",
        ),
    ] {
        let reply = call(json!({"path":"a.pptx","ops":ops})).await;
        let error = &reply["result"]["structuredContent"]["error"];
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        assert_eq!(
            (&error["code"], &error["op_index"]),
            (&json!(code), &json!(at)),
            "{reply}"
        );
        assert!(
            error["message"].as_str().unwrap().contains(reason),
            "{reply}"
        );
        assert!(
            error["hint"].as_str().unwrap().contains("pptx_help"),
            "{reply}"
        );
        assert_eq!(fs::read(root.join("a.pptx")).unwrap(), bytes);
    }
    // Errors from opening or saving the deck belong to no op.
    for args in [
        json!({"path":"missing.pptx","ops":[add, add]}),
        json!({"path":"a.pptx","output_path":"other.pptx","ops":[add]}),
    ] {
        fs::write(root.join("other.pptx"), b"taken").unwrap();
        let reply = call(args).await;
        let error = &reply["result"]["structuredContent"]["error"];
        assert_eq!(error["code"], "op_failed", "{reply}");
        assert!(error.get("op_index").is_none(), "{reply}");
    }
    let vars = json!([
        {"op":"shape","action":"add","params":{"slide_id":256,"text":"{{who}}"}},
        {"op":"fill","params":{"vars":{"who":"Alex"}}},
        {"op":"table","params":{"slide_id":256,"rows":[["x"]]}},
        {"op":"shape","action":"z_order","params":{"slide_id":256,"shape_id":3,"index":0}},
        {"op":"chart","action":"upsert","params":{"slide_id":256,"series":[{"name":"n","categories":["a","b"],"values":[1,null]}]}}
    ]);
    let reply = http(
        &app,
        "/mcp",
        Some(tool("pptx_edit", json!({"path":"a.pptx","ops":vars}))),
    )
    .await
    .1;
    assert_eq!(
        reply["result"]["structuredContent"]["saved"], true,
        "{reply}"
    );
    let slide = &call_get(root)["slides"][0];
    assert_eq!(slide["shapes"][0]["kind"], "table");
    assert_eq!(slide["shapes"][1]["text"], "Alex");
    // A root confirm approves the only op.
    let args =
        json!({"path":"a.pptx","confirm":true,"ops":[{"op":"sanitize","params":{"notes":true}}]});
    assert_eq!(
        stdio(root, false, &tool("pptx_edit", args))["result"]["isError"],
        false
    );
}

fn call_get(root: &Path) -> Value {
    call(root, "get", json!({"path":"a.pptx"}))
}

#[tokio::test]
async fn mcp_edit_keeps_signature_and_macro_consent() {
    let d = tempdir().unwrap();
    let root = d.path();
    let bytes = signed_macro_deck();
    fs::write(root.join("signed.pptm"), &bytes).unwrap();
    let app = serve::router(PathScope::new(Some(root)).unwrap(), false);
    let ops = json!([{"op":"slide","action":"hidden","params":{"slide_id":256,"hidden":true}}]);
    let edit = |extra: Value| {
        let mut args = json!({"path":"signed.pptm","ops":ops});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        http(&app, "/mcp", Some(tool("pptx_edit", args)))
    };
    for (extra, reason) in [
        (json!({"strip_signatures":true}), "different file"),
        (json!({"output_path":"out.pptm"}), "sign"),
        (
            json!({"strip_signatures":true,"output_path":"out.pptx"}),
            "macro",
        ),
    ] {
        let reply = edit(extra).await.1;
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        assert!(reply.to_string().contains(reason), "{reason}: {reply}");
    }
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    for (path, flag) in [("a.pptx", "strip_macros"), ("b.pptx", "allow_macro_loss")] {
        let reply = edit(json!({"strip_signatures":true,"output_path":path,flag:true}))
            .await
            .1;
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        let deck = PptxDeck::open(root.join(path)).unwrap();
        assert!(!deck.has_vba_macros() && !deck.is_digitally_signed());
    }
    assert_eq!(fs::read(root.join("signed.pptm")).unwrap(), bytes);
}

#[tokio::test]
async fn mcp_markdown_import_leaves_no_blank_slide() {
    let d = blank_dir();
    let root = d.path();
    let app = serve::router(PathScope::new(Some(root)).unwrap(), false);
    let import = json!({"op":"import_markdown","params":{"markdown":"## Results\n- Revenue rose\n> Thank the team\n\n## Outlook\n- Hiring\n> Take questions"}});
    // A new path and a deck fresh from pptx_new.
    for path in ["new.pptx", "a.pptx"] {
        let args = json!({"path":path,"ops":[import]});
        let reply = http(&app, "/mcp", Some(tool("pptx_edit", args))).await.1;
        assert_eq!(
            reply["result"]["structuredContent"]["slide_count"], 2,
            "{reply}"
        );
        let get = mcp_both(root, &app, false, tool("pptx_get", json!({"path":path}))).await;
        let slides = get["result"]["structuredContent"]["slides"]
            .as_array()
            .unwrap();
        assert_eq!(slides.len(), 2);
        for (slide, [title, body, notes]) in slides.iter().zip([
            ["Results", "Revenue rose", "Thank the team"],
            ["Outlook", "Hiring", "Take questions"],
        ]) {
            assert_ne!(slide["slide_id"], 256);
            assert_eq!(
                (&slide["title"], &slide["notes"]),
                (&json!(title), &json!(notes))
            );
            assert_eq!(slide["shapes"][1]["text"], body);
        }
        let audit = tool("pptx_inspect", json!({"op":"audit","path":path}));
        let audit = mcp_both(root, &app, false, audit).await;
        let findings = audit["result"]["structuredContent"]["findings"]
            .as_array()
            .unwrap();
        assert!(
            findings.iter().all(|f| f["check"] != "empty_slide"),
            "{audit}"
        );
    }
    // A second import appends.
    let args = json!({"path":"a.pptx","ops":[import]});
    let reply = stdio(root, false, &tool("pptx_edit", args));
    assert_eq!(
        reply["result"]["structuredContent"]["slide_count"], 4,
        "{reply}"
    );
}

#[test]
fn markdown_import_keeps_an_edited_first_slide() {
    let edits = [
        json!({"op":"shape","action":"add","slide_id":256,"text":"Cover"}),
        json!({"op":"notes","action":"set","slide_id":256,"text":"Welcome"}),
        json!({"op":"comment","action":"add","slide_id":256,"author":"Lee","text":"Add a cover"}),
        json!({"op":"slide","action":"background","slide_id":256,"fill":"102640"}),
        json!({"op":"transition","slide_id":256,"transition":{"kind":"fade"}}),
        json!({"op":"slide","action":"hidden","slide_id":256,"hidden":true}),
        json!({"op":"slide","action":"layout","slide_id":256,"layout_part":"ppt/slideLayouts/slideLayout2.xml"}),
        json!({"op":"slide","action":"master","layout_part":"ppt/slideLayouts/slideLayout1.xml","fill":"102640"}),
        json!({"op":"slide","action":"master","layout_part":"ppt/slideMasters/slideMaster1.xml","fill":"102640"}),
        json!({"op":"section","action":"upsert","id":"s1","name":"Intro","slide_ids":[256]}),
        json!({"op":"slide","action":"add"}),
    ];
    for edit in edits {
        let d = blank_dir();
        call(d.path(), "edit", json!({"path":"a.pptx","edits":[edit]}));
        let before = call_get(d.path())["slides"].as_array().unwrap().clone();
        call(
            d.path(),
            "import-markdown",
            json!({"path":"a.pptx","markdown":"## Next"}),
        );
        let after = call_get(d.path());
        let after = after["slides"].as_array().unwrap();
        assert_eq!(after.len(), before.len() + 1, "{edit}");
        assert_eq!(after[..before.len()], before, "{edit}");
        assert_eq!(after.last().unwrap()["title"], "Next");
        // The same edit earlier in one batch counts too.
        let d = blank_dir();
        let batch = json!([edit, {"op":"import-markdown","markdown":"## Next"}]);
        let saved = call(d.path(), "edit", json!({"path":"a.pptx","edits":batch}));
        assert_eq!(saved["slide_count"], after.len(), "{edit}");
    }
    // A layout the first slide does not use leaves that slide untouched.
    let d = blank_dir();
    let batch = json!([
        {"op":"slide","action":"master","layout_part":"ppt/slideLayouts/slideLayout2.xml","fill":"102640"},
        {"op":"import-markdown","markdown":"## Next"}
    ]);
    let saved = call(d.path(), "edit", json!({"path":"a.pptx","edits":batch}));
    assert_eq!(saved["slide_count"], 1);
}

#[tokio::test]
async fn mcp_standalone_ops_report_op_index_zero_on_failure() {
    let d = blank_dir();
    let root = d.path();
    let bytes = fs::read(root.join("a.pptx")).unwrap();
    let app = serve::router(PathScope::new(Some(root)).unwrap(), false);
    let sanitize = json!([{"op":"sanitize","params":{"notes":true,"confirm":true}}]);
    let import = |params: Value| json!([{"op":"import_markdown","params":params}]);
    for (args, op) in [
        (json!({"dir":"a.pptx","ops":[{"op":"index"}]}), "index"),
        (json!({"dir":"../outside","ops":[{"op":"index"}]}), "index"),
        (json!({"path":"missing.pptx","ops":sanitize}), "sanitize"),
        (
            json!({"path":"new.pptx","ops":import(json!({"markdown_path":"missing.md"}))}),
            "import_markdown",
        ),
        // Fails while saving over an existing file.
        (
            json!({"path":"new.pptx","output_path":"a.pptx","ops":import(json!({"markdown":"## A"}))}),
            "import_markdown",
        ),
    ] {
        let msg = tool("pptx_edit", args);
        for reply in [
            stdio(root, false, &msg),
            http(&app, "/mcp", Some(msg.clone())).await.1,
        ] {
            let error = &reply["result"]["structuredContent"]["error"];
            assert_eq!(reply["result"]["isError"], true, "{reply}");
            assert_eq!(
                (&error["code"], &error["op_index"], &error["op"]),
                (&json!("op_failed"), &json!(0), &json!(op)),
                "{msg} {reply}"
            );
        }
    }
    assert_eq!(fs::read(root.join("a.pptx")).unwrap(), bytes);
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
}

#[tokio::test]
async fn mcp_errors_drop_the_schema_to_fit_the_output_budget() {
    let d = blank_dir();
    let root = d.path();
    let scope = PathScope::new(Some(root)).unwrap();
    let small = serve::router_with_budget(scope.clone(), false, 1024);
    let full = serve::router(scope, false);
    let add = json!({"op":"shape","action":"add","params":{"slide_id":256,"text":"keep"}});
    for (action, params, code) in [
        (
            "add",
            json!({"slide_id":256,"text":"x","fill":"pink"}),
            "op_failed",
        ),
        (
            "add",
            json!({"slide_id":256,"text":"x","colour":"pink"}),
            "invalid_params",
        ),
        (
            "update",
            json!({"slide_id":256,"shape_id":99,"text":"x"}),
            "op_failed",
        ),
    ] {
        let op = json!({"op":"shape","action":action,"params":params});
        let msg = tool("pptx_edit", json!({"path":"a.pptx","ops":[add, op]}));
        let mut expected = http(&full, "/mcp", Some(msg.clone())).await.1["result"]
            ["structuredContent"]["error"]
            .take();
        assert!(expected.to_string().chars().count() > 1024, "{expected}");
        assert!(expected.as_object_mut().unwrap().remove("schema").is_some());
        assert_eq!(
            (&expected["code"], &expected["op_index"]),
            (&json!(code), &json!(1))
        );
        for reply in [
            stdio_with(root, &["--max-output-chars", "1024"], &msg),
            http(&small, "/mcp", Some(msg.clone())).await.1,
        ] {
            let result = &reply["result"];
            assert_eq!(result["isError"], true, "{reply}");
            assert_eq!(result["structuredContent"]["error"], expected, "{reply}");
            assert!(result["content"][0]["text"].as_str().unwrap().len() <= 1024);
            for key in ["message", "hint"] {
                assert!(!expected[key].as_str().unwrap().is_empty(), "{reply}");
            }
        }
    }
}

#[tokio::test]
async fn mcp_get_without_slide_id_pages_the_whole_deck() {
    let d = tempdir().unwrap();
    let root = d.path();
    fs::write(root.join("a.pptx"), KR).unwrap();
    let whole = call_get(root);
    let largest = whole["slides"].as_array().unwrap().iter();
    let budget = largest
        .map(|s| s.to_string().chars().count())
        .max()
        .unwrap()
        + 40;
    let scope = PathScope::new(Some(root)).unwrap();
    let app = serve::router_with_budget(scope, false, budget);
    let mut args = json!({"path":"a.pptx"});
    let mut slides = Vec::new();
    for page in 1.. {
        let reply = http(&app, "/mcp", Some(tool("pptx_get", args.clone())))
            .await
            .1;
        let body = &reply["result"]["structuredContent"];
        slides.extend(body["slides"].as_array().unwrap().iter().cloned());
        if body["next_offset"].is_null() {
            assert!(page > 1, "one page held the whole deck");
            break;
        }
        args["offset"] = body["next_offset"].clone();
    }
    assert_eq!(json!(slides), whole["slides"]);
}
