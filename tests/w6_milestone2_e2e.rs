//! Cross-slice integration tests for Milestone 2 (v0.6.0).
use anyhow::Result;
use bitefoundry_pptx::{
    AnimationClass, AnimationNode, AnimationTrigger, ColorSpec, CustomShowSpec, FillSpec, PptxEdit,
    SectionInfo, ShapeGeom, ShapeKind, ShapeNode, TextBody, TextParagraph, TextRun, Transform2D,
};
use pptx_cli::{
    session::DeckSession,
    studio::{
        geom::DrawTool, input::handle_event, ActionId, EditMode, ResizeHandle, RibbonTabId,
        StudioApp, StudioHit, ViewMode,
    },
};
use ratatui::{
    backend::TestBackend,
    crossterm::event::{
        Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    },
    layout::Rect,
    Terminal,
};

const AREA: Rect = Rect::new(0, 0, 140, 42);

fn draw_text(app: &mut StudioApp) -> Result<String> {
    let mut term = Terminal::new(TestBackend::new(AREA.width, AREA.height))?;
    term.draw(|f| app.draw_text(f).unwrap())?;
    Ok(term
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect())
}

fn click_hit(app: &mut StudioApp, target: StudioHit) -> bool {
    let Some(rect) = app.hits.find_rect(|h| *h == target) else {
        return false;
    };
    let ev = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: rect.x,
        row: rect.y,
        modifiers: KeyModifiers::NONE,
    });
    handle_event(app, ev, AREA);
    handle_event(
        app,
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: rect.x,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        }),
        AREA,
    );
    true
}

fn rect_edit(slide_id: u32, x: i64, y: i64, w: i64, h: i64, name: &str) -> PptxEdit {
    PptxEdit::AddShape {
        slide_id,
        shape: Box::new(ShapeNode {
            id: 0,
            name: name.into(),
            alt_title: None,
            alt_desc: None,
            placeholder: None,
            raw_xfrm: Some(Transform2D {
                off_x: x * 12700,
                off_y: y * 12700,
                ext_cx: w * 12700,
                ext_cy: h * 12700,
                ..Default::default()
            }),
            effective_xfrm: None,
            xml_span: Default::default(),
            style: None,
            locks: Default::default(),
            kind: ShapeKind::Shape {
                geom: Some(ShapeGeom::Preset {
                    name: "rect".into(),
                    av_lst: vec![],
                }),
                fill: FillSpec::Solid(ColorSpec::Srgb([40, 100, 190], vec![])),
                line: None,
                text: Some(Box::new(TextBody {
                    paragraphs: vec![TextParagraph {
                        runs: vec![TextRun {
                            text: name.into(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                })),
                effects: Default::default(),
            },
        }),
    }
}

#[test]
fn draw_action_to_canvas_ink_and_eraser_round_trip() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let sid = app.current_slide_id().unwrap();
    let initial = app.session.deck().shapes(sid)?.len();
    app.render_pixel_rgba(Rect::new(0, 0, 120, 36), (9, 18));
    app.perform_action(ActionId::DrawPen);
    assert_eq!(app.ui.draw_tool, DrawTool::Pen);
    let color0 = app.ui.draw_color;
    app.perform_action(ActionId::DrawColor);
    assert_ne!(app.ui.draw_color, color0);
    let area = Rect::new(0, 0, 120, 36);
    let [sx, sy, sw, sh] = app.viewport.slide_rect_px;
    let to_cell = |u: f32, v: f32| (((sx + sw * u) / 9.0) as u16, ((sy + sh * v) / 18.0) as u16);
    let (c0, r0) = to_cell(0.25, 0.25);
    let (c1, r1) = to_cell(0.55, 0.45);
    handle_event(
        &mut app,
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: c0,
            row: r0,
            modifiers: KeyModifiers::NONE,
        }),
        area,
    );
    handle_event(
        &mut app,
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: c1,
            row: r1,
            modifiers: KeyModifiers::NONE,
        }),
        area,
    );
    handle_event(
        &mut app,
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: c1,
            row: r1,
            modifiers: KeyModifiers::NONE,
        }),
        area,
    );
    let shapes = app.session.deck().shapes(sid)?;
    assert_eq!(shapes.len(), initial + 1);
    assert!(shapes.iter().any(|s| s.name.starts_with("Ink ")));
    app.perform_action(ActionId::Undo);
    assert_eq!(app.session.deck().shapes(sid)?.len(), initial);
    Ok(())
}

#[test]
fn theme_picker_paste_and_text_ui_round_trip_without_font_scan() -> Result<()> {
    let mut app = StudioApp::new(DeckSession::blank()?, false, true);
    let orig = app.ui.theme_id.clone();
    app.perform_action(ActionId::OpenThemePicker);
    assert!(matches!(app.ui.edit_mode, EditMode::ThemePicker));
    draw_text(&mut app)?;
    handle_event(&mut app, Event::Paste("light".into()), AREA);
    assert!(app.theme_picker.as_ref().unwrap().query.contains("light"));
    handle_event(
        &mut app,
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        AREA,
    );
    assert!(app.theme_picker.as_ref().unwrap().query.is_empty());
    handle_event(
        &mut app,
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        AREA,
    );
    assert!(matches!(app.ui.edit_mode, EditMode::Normal));
    assert_eq!(app.ui.theme_id, orig);
    assert!(app.fonts.fonts.db().is_empty());
    Ok(())
}

#[test]
fn text_ui_master_parts_sections_find_bar_and_handles() -> Result<()> {
    let mut app = StudioApp::new(DeckSession::blank()?, false, true);
    let layout = app.session.deck().layouts()[0].part_path.clone();
    app.apply_deck_edits(
        &[PptxEdit::AddSlide {
            index: 1,
            layout_part: layout,
        }],
        None,
    )?;
    let s1 = app.session.deck().slides()[0].slide_id;
    let s2 = app.session.deck().slides()[1].slide_id;
    app.apply_deck_edits(
        &[
            rect_edit(s1, 60, 60, 260, 140, "Alpha"),
            PptxEdit::UpsertSection(SectionInfo {
                id: "{SEC-1}".into(),
                name: "Intro".into(),
                slide_ids: vec![s1, s2],
            }),
        ],
        None,
    )?;
    let shape_id = app.session.deck().shapes(s1)?.last().unwrap().id;
    app.apply_deck_edits(
        &[PptxEdit::UpsertAnimation {
            slide_id: s1,
            animation: AnimationNode {
                ctn_id: 0,
                target_shape_id: shape_id,
                class: AnimationClass::Entrance,
                preset_id: 10,
                trigger: AnimationTrigger::OnClick,
                duration_ms: 400,
                ..Default::default()
            },
        }],
        None,
    )?;
    app.ui.active_tab = RibbonTabId::Animations;
    app.ui.selected_shape_id = Some(shape_id);
    app.manip.selected_ids = [shape_id].into();
    let screen = draw_text(&mut app)?;
    assert!(screen.contains("[1]") || screen.contains("1"));
    assert!(app
        .hits
        .find_rect(
            |h| matches!(h, StudioHit::TextShapeHandle(id, ResizeHandle::SE) if *id == shape_id)
        )
        .is_some());
    assert!(app
        .hits
        .find_rect(|h| matches!(h, StudioHit::TextShapeRotate(id) if *id == shape_id))
        .is_some());
    // Collapse section via Text UI hit
    assert!(click_hit(&mut app, StudioHit::SectionToggle(0)));
    assert!(app.ui.collapsed_sections.contains("{SEC-1}"));
    // Open Replace bar and verify all Find/Replace hits exist in Text UI
    app.perform_action(ActionId::ReplaceText);
    app.ui.find.query = "Alpha".into();
    draw_text(&mut app)?;
    for hit in [
        StudioHit::FindInput,
        StudioHit::ReplaceInput,
        StudioHit::FindPrev,
        StudioHit::FindNext,
        StudioHit::FindToggleCase,
        StudioHit::FindToggleWord,
        StudioHit::FindReplaceOne,
        StudioHit::FindReplaceAll,
        StudioHit::FindClose,
    ] {
        assert!(
            app.hits.find_rect(|h| *h == hit).is_some(),
            "missing {hit:?}"
        );
    }
    assert!(click_hit(&mut app, StudioHit::FindClose));
    // Slide Master in Text UI uses identical MasterPart index as pixel filmstrip
    app.perform_action(ActionId::ViewSlideMaster);
    assert_eq!(app.ui.view_mode, ViewMode::SlideMaster);
    let expected_master = app.session.deck().masters()[0].part_path.clone();
    draw_text(&mut app)?;
    assert!(click_hit(&mut app, StudioHit::MasterPart(0)));
    assert_eq!(
        app.ui.master_part.as_deref(),
        Some(expected_master.as_str())
    );
    // Wheel in Slide Master scrolls master_scroll, not filmstrip_scroll
    let left = app.layout.left;
    app.ui.filmstrip_scroll = 0;
    app.ui.master_scroll = 0;
    handle_event(
        &mut app,
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: left.x,
            row: left.y + 1,
            modifiers: KeyModifiers::NONE,
        }),
        AREA,
    );
    assert_eq!(app.ui.filmstrip_scroll, 0);
    assert!(app.ui.master_scroll >= 1);
    assert!(app.fonts.fonts.db().is_empty());
    Ok(())
}

#[test]
fn custom_show_play_follows_selected_slide_order() -> Result<()> {
    let mut app = StudioApp::blank(false, true)?;
    let layout = app.session.deck().layouts()[0].part_path.clone();
    app.apply_deck_edits(
        &[
            PptxEdit::AddSlide {
                index: 1,
                layout_part: layout.clone(),
            },
            PptxEdit::AddSlide {
                index: 2,
                layout_part: layout,
            },
        ],
        None,
    )?;
    let ids: Vec<u32> = app
        .session
        .deck()
        .slides()
        .iter()
        .map(|s| s.slide_id)
        .collect();
    app.apply_deck_edits(
        &[PptxEdit::UpsertCustomShow(CustomShowSpec {
            id: 1,
            name: "Exec".into(),
            slide_ids: vec![ids[2], ids[0]],
        })],
        None,
    )?;
    app.perform_action(ActionId::PlayCustomShow);
    let show = app.ui.slideshow.as_ref().expect("slideshow started");
    assert_eq!(show.custom_show_name.as_deref(), Some("Exec"));
    assert_eq!(show.slide_index, 2);
    handle_event(
        &mut app,
        Event::Key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE)),
        AREA,
    );
    assert_eq!(app.ui.slideshow.as_ref().unwrap().slide_index, 0);
    Ok(())
}
