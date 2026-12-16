use anyhow::Result;
use bitefoundry_pptx::{
    PptxEdit, ShapeKind, ShapeNode, TextBody, TextParagraph, TextRun, TextStyle, Transform2D,
};
use pptx_cli::{
    render::SceneOp,
    studio::{
        canvas_edit::{hit_test_handle, hit_test_shape, perform_action},
        clipboard::{
            osc52_sequence, paste_shapes_edits, InternalClip, MemoryClipboard, StudioClipboard,
        },
        input::handle_event,
        ActionId::*,
        DragKind, EditMode,
        ResizeHandle::*,
        SlideViewport, StudioApp, StudioHit,
    },
};
use ratatui::{
    crossterm::event::{
        Event, KeyCode, KeyEvent, KeyModifiers as Mods,
        MouseButton::Left,
        MouseEvent,
        MouseEventKind::{self, Down, Drag, Up},
    },
    layout::Rect,
};

const PT: i64 = 12700;
const AREA: Rect = Rect::new(0, 0, 960, 540);

fn shape(x: i64, y: i64) -> Transform2D {
    Transform2D {
        off_x: x * PT,
        off_y: y * PT,
        ext_cx: 100 * PT,
        ext_cy: 60 * PT,
        ..Default::default()
    }
}

fn nodes(app: &StudioApp) -> Vec<ShapeNode> {
    app.session.deck().shapes(app.ui.selected_slide_id).unwrap()
}

fn coords(app: &StudioApp) -> Vec<Transform2D> {
    nodes(app)
        .into_iter()
        .map(|s| s.raw_xfrm.unwrap())
        .collect()
}

fn workspace(xs: &[Transform2D]) -> Result<StudioApp> {
    let mut app = StudioApp::blank(false, false)?;
    let slide_id = app.ui.selected_slide_id;
    for x in xs {
        app.perform_action(InsertRect);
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

fn mouse(app: &mut StudioApp, kind: MouseEventKind, [column, row]: [u16; 2], shift: bool) {
    handle_event(
        app,
        Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: if shift { Mods::SHIFT } else { Mods::NONE },
        }),
        AREA,
    );
}
fn click(app: &mut StudioApp, p: [u16; 2], shift: bool) {
    mouse(app, Down(Left), p, shift);
    mouse(app, Up(Left), p, shift);
}

fn key(app: &mut StudioApp, code: KeyCode, mods: Mods) {
    handle_event(app, Event::Key(KeyEvent::new(code, mods)), AREA);
}

#[test]
fn inverse_hit_order_flip_rotation_and_group_frame() -> Result<()> {
    let mut top = shape(100, 100);
    top.rot_60k = 45 * 60000;
    top.flip_h = true;
    let mut app = workspace(&[shape(100, 100), top])?;
    let ids = nodes(&app);
    let slide_id = app.ui.selected_slide_id;
    let scene = app.ensure_scene(slide_id)?;
    assert_eq!(hit_test_shape(scene, [150., 130.]), Some(ids[1].id));
    assert_eq!(hit_test_shape(scene, [102., 156.]), Some(ids[0].id));
    assert_eq!(hit_test_shape(scene, [132., 84.]), Some(ids[1].id));
    assert_eq!(hit_test_shape(scene, [95., 80.]), None);
    app.manip.selected_ids = ids.iter().map(|s| s.id).collect();
    perform_action(&mut app, GroupShapes)?;
    let shape_id = app.ui.selected_shape_id.unwrap();
    let xfrm = Transform2D {
        flip_v: true,
        ext_cx: 200 * PT,
        rot_60k: 90 * 60000,
        ..shape(300, 200)
    };
    app.apply_deck_edits(
        &[PptxEdit::MoveResizeRotateShape {
            slide_id,
            shape_id,
            xfrm,
        }],
        None,
    )?;
    let scene = app.ensure_scene(slide_id)?;
    assert_eq!(hit_test_shape(scene, [400., 230.]), Some(ids[1].id));
    assert_eq!(hit_test_shape(scene, [150., 130.]), None);
    Ok(())
}

#[test]
fn snapped_move_is_a_single_undoable_batch() -> Result<()> {
    let original = [shape(100, 100), shape(220, 100), shape(400, 200)];
    let mut app = workspace(&original)?;
    click(&mut app, [140, 120], false);
    click(&mut app, [260, 120], true);
    let epoch = app.deck_epoch;
    mouse(&mut app, Down(Left), [140, 120], false);
    mouse(&mut app, Drag(Left), [215, 158], false);
    assert!(!app.manip.snap_guides.iter().any(|g| g.vertical));
    mouse(&mut app, Drag(Left), [216, 158], false);
    assert!(app
        .manip
        .snap_guides
        .iter()
        .any(|g| g.vertical && g.pos_pt == 400.));
    assert!(app
        .manip
        .snap_guides
        .iter()
        .any(|g| !g.vertical && g.pos_pt == 200.));
    assert_eq!(app.manip.previews.len(), 2);
    assert_eq!(coords(&app), original);
    assert_eq!(app.deck_epoch, epoch);
    mouse(&mut app, Up(Left), [216, 158], false);
    assert_eq!(
        coords(&app),
        [shape(180, 140), shape(300, 140), original[2]]
    );
    assert_eq!(app.deck_epoch, epoch + 1);
    assert!(app.manip.snap_guides.is_empty() && app.manip.previews.is_empty());
    app.perform_action(Undo);
    assert_eq!(coords(&app), original);
    Ok(())
}

#[test]
fn handles_clamp_lock_and_rotate() -> Result<()> {
    let x = shape(100, 100);
    let mut app = workspace(&[x])?;
    click(&mut app, [150, 130], false);
    let id = app.ui.selected_shape_id.unwrap();
    for (handle, p) in [
        (NW, [100, 100]),
        (N, [150, 100]),
        (NE, [200, 100]),
        (E, [200, 130]),
        (SE, [200, 160]),
        (S, [150, 160]),
        (SW, [100, 160]),
        (W, [100, 130]),
    ] {
        assert_eq!(
            hit_test_handle(&x, p.map(f32::from), 1.),
            Some(DragKind::Resize(handle))
        );
        mouse(&mut app, Down(Left), p, false);
        assert_eq!(app.manip.drag, Some(DragKind::Resize(handle)));
        mouse(&mut app, Drag(Left), [p[0] + 10, p[1] + 10], true);
        let preview = app.manip.previews[&id];
        assert!((preview.ext_cx * 3 - preview.ext_cy * 5).abs() < 5);
        assert_ne!(preview, x);
        mouse(&mut app, Up(Left), p, false);
    }
    mouse(&mut app, Down(Left), [200, 160], false);
    mouse(&mut app, Up(Left), [75, 45], false);
    let tiny = coords(&app)[0];
    assert_eq!((tiny.ext_cx, tiny.ext_cy), (8 * PT, 8 * PT));
    app.perform_action(Undo);
    click(&mut app, [150, 130], false);
    assert_eq!(hit_test_handle(&x, [150., 76.], 1.), Some(DragKind::Rotate));
    mouse(&mut app, Down(Left), [150, 76], false);
    mouse(&mut app, Drag(Left), [206, 128], true);
    assert_eq!(app.manip.live_angle_deg, Some(90.));
    assert_eq!(coords(&app), [x]);
    mouse(&mut app, Up(Left), [206, 128], true);
    let rotated = coords(&app)[0];
    assert_eq!(rotated.rot_60k, 90 * 60000);
    assert_eq!(
        hit_test_handle(&rotated, [204., 130.], 1.),
        Some(DragKind::Rotate)
    );
    mouse(&mut app, Down(Left), [150, 180], false);
    mouse(&mut app, Up(Left), [150, 210], false);
    let resized = coords(&app)[0];
    assert_eq!(resized.ext_cx, 130 * PT);
    assert_eq!(resized.off_y, 115 * PT);
    Ok(())
}

#[test]
fn marquee_arrange_stack_and_group() -> Result<()> {
    let mut app = workspace(&[shape(100, 100), shape(230, 180), shape(500, 320)])?;
    let ids: Vec<_> = nodes(&app).iter().map(|s| s.id).collect();
    click(&mut app, [140, 120], false);
    click(&mut app, [250, 200], true);
    assert_eq!(app.manip.selected_ids.len(), 2);
    click(&mut app, [250, 200], true);
    assert_eq!(app.ui.selected_shape_id, Some(ids[0]));
    perform_action(&mut app, BringToFront)?;
    assert_eq!(nodes(&app).last().unwrap().id, ids[0]);
    perform_action(&mut app, SendToBack)?;
    assert_eq!(nodes(&app)[0].id, ids[0]);
    for action in [BringForward, SendBackward] {
        perform_action(&mut app, action)?;
    }
    assert_eq!(nodes(&app)[0].id, ids[0]);
    mouse(&mut app, Down(Left), [50, 80], false);
    mouse(&mut app, Drag(Left), [502, 322], false);
    assert_eq!(app.manip.drag, Some(DragKind::Marquee));
    mouse(&mut app, Up(Left), [502, 322], false);
    assert_eq!(app.manip.selected_ids.len(), 3);
    perform_action(&mut app, DistributeH)?;
    perform_action(&mut app, DistributeV)?;
    assert_eq!(coords(&app)[1], shape(300, 210));
    let epoch = app.deck_epoch;
    perform_action(&mut app, AlignCenter)?;
    assert_eq!(app.deck_epoch, epoch + 1);
    assert!(coords(&app).iter().all(|x| x.off_x == 300 * PT));
    app.perform_action(Undo);
    app.manip.selected_ids = ids.iter().copied().collect();
    perform_action(&mut app, AlignLeft)?;
    assert!(coords(&app).iter().all(|x| x.off_x == 100 * PT));
    perform_action(&mut app, GroupShapes)?;
    assert!(matches!(&nodes(&app)[0].kind,ShapeKind::Group{children,..} if children.len()==3));
    perform_action(&mut app, UngroupShapes)?;
    assert_eq!(nodes(&app).len(), 3);
    assert_eq!(app.manip.selected_ids.len(), 3);
    click(&mut app, [10, 10], false);
    click(&mut app, [150, 130], false);
    perform_action(&mut app, AlignCenter)?;
    assert_eq!(
        coords(&app)[0].off_x,
        app.session.deck().summary().slide_size.cx_emu / 2 - 50 * PT
    );
    Ok(())
}

#[test]
fn rotated_text_click_ime_and_f6_keep_rich_runs() -> Result<()> {
    let mut x = shape(200, 100);
    x.ext_cx = 250 * PT;
    x.ext_cy = 150 * PT;
    x.rot_60k = 45 * 60000;
    let mut app = workspace(&[x])?;
    let slide_id = app.ui.selected_slide_id;
    let shape_id = nodes(&app)[0].id;
    let text = TextBody {
        paragraphs: vec![
            TextParagraph {
                runs: vec![
                    TextRun {
                        text: "中".into(),
                        style: TextStyle {
                            bold: Some(true),
                            size_100pt: Some(2200),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                    TextRun {
                        text: "한글".into(),
                        style: TextStyle {
                            italic: Some(true),
                            size_100pt: Some(2000),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            TextParagraph {
                level: 1,
                runs: vec![TextRun {
                    text: "次".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    app.apply_deck_edits(
        &[PptxEdit::SetText {
            slide_id,
            shape_id,
            text,
        }],
        None,
    )?;
    let scene = app.ensure_scene(slide_id)?;
    let run = scene
        .ops
        .iter()
        .find_map(|op| match op {
            SceneOp::DrawText { runs, .. } => runs.iter().find(|r| r.text == "中"),
            _ => None,
        })
        .unwrap();
    let [a, b, c, d, tx, ty] = scene.hit_bounds[0].transform;
    let g = &run.glyphs[0];
    let u = run.baseline[0] + g.x + g.w;
    let v = run.baseline[1] - run.size_pt * 0.3;
    let p = [(a * u + c * v + tx) as u16, (b * u + d * v + ty) as u16];
    click(&mut app, p, false);
    click(&mut app, p, false);
    assert_eq!(app.editor.caret, 3);
    assert_eq!(
        app.manip.text_draft.as_ref().unwrap().run_boundaries.len(),
        3
    );
    let epoch = app.deck_epoch;
    key(&mut app, KeyCode::Char(' '), Mods::SHIFT);
    key(&mut app, KeyCode::Char('g'), Mods::NONE);
    key(&mut app, KeyCode::F(6), Mods::NONE);
    assert!(app.text_ui && app.editor.composing());
    for ch in "ks".chars() {
        key(&mut app, KeyCode::Char(ch), Mods::NONE);
    }
    assert_eq!(app.draft, "中한한글\n次");
    assert_eq!(app.manip.text_draft.as_ref().unwrap().plain, app.draft);
    key(&mut app, KeyCode::F(6), Mods::NONE);
    key(&mut app, KeyCode::Right, Mods::SHIFT);
    assert_eq!(
        app.manip.text_draft.as_ref().unwrap().selection,
        Some((6, 9))
    );
    let area = Rect::new(0, 0, 140, 42);
    let selected = app.render_pixel_rgba(area, (8, 16)).unwrap();
    key(&mut app, KeyCode::Left, Mods::NONE);
    let unselected = app.render_pixel_rgba(area, (8, 16)).unwrap();
    assert!(selected.2 != unselected.2);
    assert_eq!(app.deck_epoch, epoch);
    key(&mut app, KeyCode::Enter, Mods::CONTROL);
    assert_eq!(app.deck_epoch, epoch + 1);
    assert!(app.manip.text_draft.is_none());
    let ShapeKind::Shape {
        text: Some(body), ..
    } = &nodes(&app)[0].kind
    else {
        panic!()
    };
    let runs = &body.paragraphs[0].runs;
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].text, "中한");
    assert_eq!(runs[0].style.bold, Some(true));
    assert_eq!(runs[1].text, "한글");
    assert_eq!(runs[1].style.italic, Some(true));
    assert_eq!(body.paragraphs[1].level, 1);
    key(&mut app, KeyCode::F(2), Mods::NONE);
    key(&mut app, KeyCode::Char('a'), Mods::CONTROL);
    handle_event(&mut app, Event::Paste("새\r\n문장".into()), area);
    assert_eq!(app.draft, "새\n문장");
    key(&mut app, KeyCode::Enter, Mods::NONE);
    assert_eq!(app.draft, "새\n문장\n");
    assert_eq!(app.deck_epoch, epoch + 1);
    key(&mut app, KeyCode::Enter, Mods::CONTROL);
    assert_eq!(app.deck_epoch, epoch + 2);
    assert_eq!(app.ui.selected_shape_id, Some(nodes(&app)[0].id));
    // Esc drops the draft without touching the deck or the undo stack.
    let undo = app.session.can_undo();
    key(&mut app, KeyCode::F(2), Mods::NONE);
    handle_event(&mut app, Event::Paste("버림".into()), area);
    key(&mut app, KeyCode::Esc, Mods::NONE);
    assert!(app.manip.text_draft.is_none());
    assert_eq!((app.deck_epoch, app.session.can_undo()), (epoch + 2, undo));
    Ok(())
}

#[test]
fn numeric_editor_in_both_views() -> Result<()> {
    let mut app = workspace(&[shape(100, 100)])?;
    click(&mut app, [150, 130], false);
    key(&mut app, KeyCode::F(4), Mods::NONE);
    app.render_pixel_rgba(Rect::new(0, 0, 140, 42), (8, 16))
        .unwrap();
    assert!(app
        .hits
        .find_rect(|h| *h == StudioHit::ModalItem(0))
        .is_some());
    key(&mut app, KeyCode::F(6), Mods::NONE);
    key(&mut app, KeyCode::Char('a'), Mods::CONTROL);
    handle_event(&mut app, Event::Paste("12.5 28 80 42 15".into()), AREA);
    key(&mut app, KeyCode::Enter, Mods::NONE);
    assert!(matches!(app.ui.edit_mode, EditMode::Normal));
    let t = coords(&app)[0];
    assert_eq!(
        (t.off_x, t.off_y, t.ext_cx, t.ext_cy, t.rot_60k),
        (25 * PT / 2, 28 * PT, 80 * PT, 42 * PT, 15 * 60000)
    );
    Ok(())
}

#[test]
fn typed_clipboard_shape_cut_slide_copy_and_osc52() -> Result<()> {
    let mut clip = StudioClipboard::new(MemoryClipboard::default());
    let mut app = workspace(&[shape(100, 100)])?;
    let id = app.ui.selected_slide_id;
    click(&mut app, [150, 130], false);
    clip.perform_action(&mut app, Copy)?;
    let Some(InternalClip::Shapes(shapes)) = &clip.internal else {
        panic!()
    };
    let plan = paste_shapes_edits(app.session.deck(), id, shapes)?;
    assert!(matches!(&plan[0],PptxEdit::AddShape{shape,..} if shape.id==0));
    clip.perform_action(&mut app, Paste)?;
    assert_eq!(coords(&app), [shape(100, 100), shape(118, 118)]);
    assert_ne!(nodes(&app)[0].id, nodes(&app)[1].id);
    clip.perform_action(&mut app, Cut)?;
    assert_eq!(nodes(&app).len(), 1);
    clip.perform_action(&mut app, Paste)?;
    assert_eq!(coords(&app)[1], shape(136, 136));
    app.manip.selected_ids = nodes(&app).iter().map(|s| s.id).collect();
    perform_action(&mut app, GroupShapes)?;
    clip.perform_action(&mut app, Copy)?;
    clip.perform_action(&mut app, Paste)?;
    assert_eq!(nodes(&app).len(), 2);
    assert!(matches!(&nodes(&app)[1].kind,ShapeKind::Group{children,..} if children.len()==2));
    app.select_slide(id);
    clip.perform_action(&mut app, Copy)?;
    assert!(matches!(clip.internal,Some(InternalClip::Slide(s)) if s==id));
    clip.perform_action(&mut app, Paste)?;
    assert_ne!(app.current_slide_id(), Some(id));
    assert_eq!(nodes(&app).len(), 2);
    assert_eq!(osc52_sequence("한글"), "\x1b]52;c;7ZWc6riA\x07");
    assert_eq!(osc52_sequence("a"), "\x1b]52;c;YQ==\x07");
    Ok(())
}

fn cursor(app: &mut StudioApp) -> Option<(u16, u16)> {
    use pptx_cli::{
        render::MediaCache,
        studio::{canvas_edit::paint_canvas_stage, StudioFonts},
    };
    let scene = app.ensure_scene(app.ui.selected_slide_id).unwrap().clone();
    let mut fonts = StudioFonts::default();
    let mut pixels = vec![0; 960 * 540 * 4];
    paint_canvas_stage(
        &app.frame_view(),
        &scene,
        &mut MediaCache::new(),
        &mut fonts.fonts,
        &mut fonts.swash,
        &mut bitefoundry_pixel_ui::PixelSurface::new(&mut pixels, 960, 540),
        &mut Default::default(),
    )
}

#[test]
fn hardware_cursor_requires_a_visible_axis_aligned_caret() -> Result<()> {
    let mut app = workspace(&[shape(100, 100)])?;
    click(&mut app, [150, 130], false);
    key(&mut app, KeyCode::Enter, Mods::NONE);
    let (x, y) = cursor(&mut app).unwrap();
    app.layout.right_drawer_overlay = Some(Rect::new(x, y, 1, 1));
    assert_eq!(cursor(&mut app), None);
    app.layout.right_drawer_overlay = None;
    key(&mut app, KeyCode::Esc, Mods::NONE);
    let slide_id = app.ui.selected_slide_id;
    let shape_id = app.ui.selected_shape_id.unwrap();
    let rotated = Transform2D {
        rot_60k: 45 * 60000,
        ..shape(100, 100)
    };
    app.apply_deck_edits(
        &[PptxEdit::MoveResizeRotateShape {
            slide_id,
            shape_id,
            xfrm: rotated,
        }],
        None,
    )?;
    app.ui.selected_shape_id = Some(shape_id);
    key(&mut app, KeyCode::F(2), Mods::NONE);
    assert_eq!(cursor(&mut app), None);
    Ok(())
}

#[test]
fn paste_plain_edit_inside_a_run_and_toggle_fill() -> Result<()> {
    let mut app = workspace(&[])?;
    handle_event(&mut app, Event::Paste("한글\r\n二".into()), AREA);
    key(&mut app, KeyCode::Enter, Mods::NONE);
    assert_eq!(app.draft, "한글\n二");
    for _ in 0..3 {
        key(&mut app, KeyCode::Left, Mods::NONE);
    }
    key(&mut app, KeyCode::Char('국'), Mods::NONE);
    key(&mut app, KeyCode::Enter, Mods::CONTROL);
    let ShapeKind::Shape {
        text: Some(body), ..
    } = &nodes(&app)[0].kind
    else {
        panic!()
    };
    assert_eq!(body.paragraphs[0].runs.len(), 1);
    assert_eq!(body.paragraphs[0].runs[0].text, "한국글");
    assert_eq!(body.paragraphs[1].runs[0].text, "二");
    key(&mut app, KeyCode::F(4), Mods::NONE);
    app.render_pixel_rgba(Rect::new(0, 0, 140, 42), (8, 16))
        .unwrap();
    let fill = app
        .hits
        .find_rect(|h| *h == StudioHit::ModalItem(0))
        .unwrap();
    click(&mut app, [fill.x, fill.y], false);
    assert!(matches!(
        &nodes(&app)[0].kind,
        ShapeKind::Shape {
            fill: bitefoundry_pptx::FillSpec::Solid(_),
            ..
        }
    ));
    Ok(())
}

#[test]
fn paste_cropped_picture_and_move_slide() -> Result<()> {
    let mut clip = StudioClipboard::new(MemoryClipboard::default());
    let mut app = workspace(&[])?;
    let slide_id = app.ui.selected_slide_id;
    let bytes = tiny_skia::Pixmap::new(8, 8).unwrap().encode_png()?;
    app.apply_deck_edits(
        &[PptxEdit::AddPicture {
            slide_id,
            bytes,
            xfrm: shape(100, 100),
            alt_desc: Some("test".into()),
            svg_bytes: None,
            alt_title: None,
            crop: None,
            effects: Default::default(),
        }],
        None,
    )?;
    let shape_id = nodes(&app)[0].id;
    let crop = Some(bitefoundry_pptx::CropRect {
        left: 1000,
        ..Default::default()
    });
    app.apply_deck_edits(
        &[PptxEdit::UpdatePicture {
            slide_id,
            shape_id,
            bytes: None,
            crop,
            svg_bytes: None,
            alt_title: None,
            alt_desc: None,
            effects: None,
        }],
        None,
    )?;
    app.ui.selected_shape_id = Some(shape_id);
    clip.perform_action(&mut app, Copy)?;
    clip.perform_action(&mut app, Paste)?;
    assert!(matches!(nodes(&app)[1].kind,ShapeKind::Picture{crop:actual,..} if actual==crop));
    app.select_slide(slide_id);
    clip.perform_action(&mut app, Cut)?;
    app.perform_action(NewSlide);
    clip.perform_action(&mut app, Paste)?;
    assert_eq!(app.current_slide_id(), Some(slide_id));
    assert_eq!(app.current_slide_index(), 1);
    assert_eq!(app.session.deck().slides().len(), 2);
    Ok(())
}
