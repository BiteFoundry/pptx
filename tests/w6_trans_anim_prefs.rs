//! Stage 3B-1 slice 2: transitions, animations, deck merge, compare and
//! split, custom shows, theme variants, media, the app theme picker,
//! preferences and draw tools, driven through the Studio's own input router,
//! painters and dialogs.
use anyhow::Result;
use bitefoundry_pptx::{AnimationClass, AnimationTrigger, MediaKind, PptxDeck, ShapeKind};
use pptx_cli::{
    session::SaveOptions,
    studio::{
        dialogs::{DialogKind, DialogState, FieldKind},
        geom::DrawTool,
        input::handle_event,
        popovers, theme_prefs, ActionId, DrawerKind, EditMode, StudioApp, StudioHit,
    },
};
use ratatui::{
    backend::TestBackend,
    crossterm::event::{
        Event, KeyCode, KeyEvent, KeyModifiers as Mods, MouseButton, MouseEvent, MouseEventKind,
    },
    layout::Rect,
    Terminal,
};
use std::{fs, path::Path, process::Command};
use tempfile::tempdir;

const AREA: Rect = Rect::new(0, 0, 200, 48);
const CELL: (u16, u16) = (9, 18);

/// Run test again in a child process with a private PPTX_DATA_DIR, so saved
/// preferences never touch the host's; true inside the child.
fn isolated(test: &str) -> Result<bool> {
    if std::env::var_os("PPTX_W6_TEST_CHILD").is_some() {
        return Ok(true);
    }
    let dir = tempdir()?;
    let status = Command::new(std::env::current_exe()?)
        .args(["--exact", test, "--nocapture"])
        .env("PPTX_W6_TEST_CHILD", "1")
        .env("PPTX_DATA_DIR", dir.path().join("data"))
        .status()?;
    assert!(status.success(), "{test} failed in its isolated child");
    Ok(false)
}

fn key(app: &mut StudioApp, code: KeyCode) {
    handle_event(app, Event::Key(KeyEvent::new(code, Mods::NONE)), AREA);
}

fn mouse(app: &mut StudioApp, kind: MouseEventKind, (column, row): (u16, u16)) {
    let ev = MouseEvent {
        kind,
        column,
        row,
        modifiers: Mods::NONE,
    };
    handle_event(app, Event::Mouse(ev), AREA);
}

fn frame(app: &mut StudioApp) {
    app.render_pixel_rgba(AREA, CELL).unwrap();
}

fn text_frame(app: &mut StudioApp) -> String {
    let mut terminal = Terminal::new(TestBackend::new(AREA.width, AREA.height)).unwrap();
    terminal.draw(|f| app.draw_text(f).unwrap()).unwrap();
    let buffer = terminal.backend().buffer();
    buffer.content.iter().map(|c| c.symbol()).collect()
}

fn find(app: &StudioApp, hit: StudioHit) -> Rect {
    app.hits
        .find_rect(|h| *h == hit)
        .unwrap_or_else(|| panic!("no hit for {hit:?}"))
}

fn press(app: &mut StudioApp, hit: StudioHit) {
    let r = find(app, hit);
    assert_eq!(app.hits.hit(r.x, r.y), Some(hit));
    mouse(app, MouseEventKind::Down(MouseButton::Left), (r.x, r.y));
    mouse(app, MouseEventKind::Up(MouseButton::Left), (r.x, r.y));
}

/// Every queued toast, oldest first; the queue is emptied so the next
/// check sees only what came after.
fn toast(app: &mut StudioApp) -> String {
    let all: Vec<_> = app
        .toasts
        .visible()
        .iter()
        .map(|t| t.message.clone())
        .collect();
    app.toasts.clear();
    all.join(" | ")
}

/// Take the open dialog out, as submitting it does.
fn take_dialog(app: &mut StudioApp) -> DialogState {
    match std::mem::replace(&mut app.ui.edit_mode, EditMode::Normal) {
        EditMode::Dialog(d) => *d,
        other => panic!("no dialog open: {other:?}"),
    }
}

fn set(d: &mut DialogState, id: &str, to: &str) {
    match &mut d
        .field_mut(id)
        .unwrap_or_else(|| panic!("no field {id}"))
        .kind
    {
        FieldKind::Text { value, .. }
        | FieldKind::Number { value, .. }
        | FieldKind::ColorHex { value, .. } => *value = to.into(),
        FieldKind::Select { selected, .. } | FieldKind::ChoiceButtons { selected, .. } => {
            *selected = to.parse().unwrap()
        }
        FieldKind::Checkbox { checked } => *checked = to == "on",
        FieldKind::FileList { path_input, .. } => *path_input = to.into(),
        _ => panic!("cannot set {id}"),
    }
}

fn slide_id(app: &StudioApp) -> u32 {
    app.current_slide_id().unwrap()
}

fn slide_ids(app: &StudioApp) -> Vec<u32> {
    app.session
        .deck()
        .slides()
        .iter()
        .map(|s| s.slide_id)
        .collect()
}

/// A blank deck with n slides, the first one current.
fn deck_with(n: usize) -> Result<StudioApp> {
    let mut app = StudioApp::blank(false, false)?;
    for _ in 1..n {
        app.perform_action(ActionId::NewSlide);
    }
    app.select_slide_by_index(0);
    assert_eq!(app.session.deck().slides().len(), n);
    Ok(app)
}

fn transition(app: &StudioApp, slide: u32) -> Option<bitefoundry_pptx::TransitionSpec> {
    app.session.deck().slide_transition(slide).unwrap()
}

#[test]
fn draw_tools_switch_and_cycle_the_ink() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    app.ui.draw_draft_pt.push([1., 2.]);
    app.perform_action(ActionId::DrawPen);
    assert_eq!(app.ui.draw_tool, DrawTool::Pen);
    assert!(app.ui.draw_draft_pt.is_empty());
    app.perform_action(ActionId::DrawHighlighter);
    assert_eq!(app.ui.draw_tool, DrawTool::Highlighter);
    app.perform_action(ActionId::DrawEraser);
    assert_eq!(app.ui.draw_tool, DrawTool::Eraser);
    app.perform_action(ActionId::DrawSelect);
    assert_eq!(app.ui.draw_tool, DrawTool::Select);
    app.perform_action(ActionId::DrawColor);
    assert_eq!(app.ui.draw_color, [220, 38, 38]);
    let t = toast(&mut app);
    assert!(t.contains("#DC2626"), "{t}");
    for want in [
        [37, 99, 235],
        [22, 163, 74],
        [234, 179, 8],
        [15, 23, 42],
        [255, 255, 255],
    ] {
        app.perform_action(ActionId::DrawColor);
        assert_eq!(app.ui.draw_color, want);
    }
    app.perform_action(ActionId::DrawColor);
    assert_eq!(app.ui.draw_color, [220, 38, 38]);
    Ok(())
}

#[test]
fn every_listed_transition_round_trips() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let sid = slide_id(&app);
    app.perform_action(ActionId::ToggleTransitionsDrawer);
    frame(&mut app);
    for (i, kind) in theme_prefs::TRANSITION_KINDS.iter().enumerate().skip(1) {
        theme_prefs::handle_hit(&mut app, StudioHit::TransitionPreset(i));
        assert!(app.toasts.is_empty(), "{kind}: {}", toast(&mut app));
        assert_eq!(
            transition(&app, sid).map(|t| t.kind).as_deref(),
            Some(*kind)
        );
    }
    Ok(())
}

#[test]
fn transition_quick_actions_keep_timing_with_undo_and_read_only() -> Result<()> {
    let mut app = deck_with(3)?;
    let sid = slide_id(&app);
    app.perform_action(ActionId::TransitionFade);
    let t = transition(&app, sid).unwrap();
    assert_eq!((t.kind.as_str(), t.duration_ms), ("fade", Some(500)));

    app.perform_action(ActionId::ToggleTransitionsDrawer);
    frame(&mut app);
    press(&mut app, StudioHit::TransitionField(0));
    press(&mut app, StudioHit::TransitionField(4));
    press(&mut app, StudioHit::TransitionField(1));
    let t = transition(&app, sid).unwrap();
    assert_eq!(t.duration_ms, Some(750));
    assert_eq!(t.advance_ms, Some(2000));
    assert_eq!(t.direction.as_deref(), Some("l"));

    // A new kind keeps the timing and drops the old direction.
    app.perform_action(ActionId::TransitionPush);
    let t = transition(&app, sid).unwrap();
    assert_eq!(
        (t.kind.as_str(), t.duration_ms, t.advance_ms),
        ("push", Some(750), Some(2000))
    );
    assert_eq!(t.direction, None);

    app.perform_action(ActionId::TransitionMorph);
    frame(&mut app);
    assert_eq!(
        transition(&app, sid).unwrap().morph_option.as_deref(),
        Some("byObject")
    );
    press(&mut app, StudioHit::TransitionField(2));
    assert_eq!(
        transition(&app, sid).unwrap().morph_option.as_deref(),
        Some("byWord")
    );
    press(&mut app, StudioHit::TransitionField(3));
    assert_eq!(transition(&app, sid).unwrap().advance_on_click, Some(false));

    // "None" keeps a transition only to carry the advance settings.
    app.perform_action(ActionId::TransitionNone);
    let t = transition(&app, sid).unwrap();
    assert_eq!((t.kind.as_str(), t.advance_ms), ("none", Some(2000)));
    app.perform_action(ActionId::Undo);
    assert_eq!(transition(&app, sid).unwrap().kind, "morph");

    // Apply to all is one undo step.
    press(&mut app, StudioHit::TransitionApplyAll);
    for id in slide_ids(&app) {
        assert_eq!(transition(&app, id).unwrap().kind, "morph");
    }
    app.perform_action(ActionId::Undo);
    assert_eq!(transition(&app, slide_ids(&app)[1]), None);
    assert_eq!(transition(&app, sid).unwrap().kind, "morph");

    let mut fresh = StudioApp::blank(false, false)?;
    let sid = slide_id(&fresh);
    fresh.perform_action(ActionId::TransitionNone);
    assert_eq!(
        transition(&fresh, sid),
        None,
        "a bare None removes the transition"
    );

    app.read_only = true;
    app.perform_action(ActionId::TransitionWipe);
    let t = toast(&mut app);
    assert!(t.contains("read-only"), "{t}");
    assert_eq!(transition(&app, slide_id(&app)).unwrap().kind, "morph");
    Ok(())
}

#[test]
fn transitions_drawer_shares_hits_in_both_views_and_walks_by_keyboard() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let sid = slide_id(&app);
    app.perform_action(ActionId::ToggleTransitionsDrawer);
    assert_eq!(
        app.right_drawer.as_ref().map(|d| d.kind),
        Some(DrawerKind::Transitions)
    );
    frame(&mut app);
    let targets = [
        StudioHit::TransitionField(0),
        StudioHit::TransitionField(4),
        StudioHit::TransitionApplyAll,
        StudioHit::TransitionPreset(1),
    ];
    let pixel: Vec<_> = targets.iter().map(|h| find(&app, *h)).collect();
    let panel = app
        .layout
        .right_drawer_overlay
        .unwrap_or(app.layout.right_drawer);
    let mut hits = bitefoundry_tui_mouse::HitMap::new();
    let mut terminal = Terminal::new(TestBackend::new(AREA.width, AREA.height))?;
    terminal.draw(|f| theme_prefs::render_text_drawer(f, panel, &app.frame_view(), &mut hits))?;
    for (hit, rect) in targets.iter().zip(&pixel) {
        assert_eq!(hits.find_rect(|h| h == hit), Some(*rect), "{hit:?}");
        assert!(panel.contains((rect.x, rect.y).into()));
    }
    let text = text_frame(&mut app);
    assert!(text.contains("Transitions") && text.contains("Apply to all"));

    // A click focuses the drawer; keys then walk and step the fields.
    frame(&mut app);
    press(&mut app, StudioHit::TransitionPreset(1));
    assert_eq!(transition(&app, sid).unwrap().kind, "fade");
    key(&mut app, KeyCode::Down);
    assert_eq!(app.ui.transition_selected, 1);
    key(&mut app, KeyCode::Right);
    assert_eq!(transition(&app, sid).unwrap().duration_ms, Some(750));
    key(&mut app, KeyCode::Left);
    key(&mut app, KeyCode::Left);
    assert_eq!(transition(&app, sid).unwrap().duration_ms, Some(250));
    frame(&mut app);

    let r = panel;
    mouse(&mut app, MouseEventKind::ScrollDown, (r.x + 2, r.y + 4));
    assert_eq!(app.right_drawer.as_ref().unwrap().scroll, 1);
    mouse(&mut app, MouseEventKind::ScrollUp, (r.x + 2, r.y + 4));
    assert_eq!(app.right_drawer.as_ref().unwrap().scroll, 0);
    key(&mut app, KeyCode::Esc);
    assert!(app.right_drawer.is_none());
    Ok(())
}

fn animations(app: &StudioApp) -> Vec<bitefoundry_pptx::AnimationNode> {
    app.session.deck().slide_animations(slide_id(app)).unwrap()
}

#[test]
fn animations_add_edit_reorder_delete_with_undo() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    app.perform_action(ActionId::AddAnimation);
    assert!(matches!(app.ui.edit_mode, EditMode::Normal));
    let t = toast(&mut app);
    assert!(t.contains("Select a shape"), "{t}");

    app.perform_action(ActionId::InsertRect);
    let first = app.ui.selected_shape_id.unwrap();
    app.perform_action(ActionId::AddAnimation);
    let mut d = take_dialog(&mut app);
    assert_eq!((d.kind, d.target_id), (DialogKind::AnimationEdit, Some(0)));
    set(&mut d, "class", "1");
    set(&mut d, "preset", "5");
    set(&mut d, "trigger", "2");
    set(&mut d, "duration_ms", "800");
    set(&mut d, "delay_ms", "100");
    theme_prefs::submit_dialog(&mut app, &d)?;
    let list = animations(&app);
    assert_eq!(list.len(), 1);
    let a = &list[0];
    assert_eq!(a.target_shape_id, first);
    assert_eq!(
        (a.class, a.preset_id, a.trigger),
        (AnimationClass::Emphasis, 26, AnimationTrigger::AfterPrev)
    );
    assert_eq!((a.duration_ms, a.delay_ms), (800, 100));

    app.perform_action(ActionId::InsertRect);
    let second = app.ui.selected_shape_id.unwrap();
    app.perform_action(ActionId::AddAnimation);
    let mut d = take_dialog(&mut app);
    set(&mut d, "class", "3");
    set(&mut d, "motion_path", "M 0 0 L 0.5 0.5 E");
    theme_prefs::submit_dialog(&mut app, &d)?;
    let list = animations(&app);
    assert_eq!(list.len(), 2);
    assert_eq!(list[1].target_shape_id, second);
    assert_eq!(list[1].class, AnimationClass::MotionPath);
    assert_eq!(list[1].motion_path.as_deref(), Some("M 0 0 L 0.5 0.5 E"));
    let (a, b) = (list[0].ctn_id, list[1].ctn_id);

    app.perform_action(ActionId::ToggleAnimationsDrawer);
    frame(&mut app);
    let text = text_frame(&mut app);
    assert!(
        text.contains("[Emph]") && text.contains("[Path]"),
        "animation rows missing"
    );
    frame(&mut app);
    press(&mut app, StudioHit::AnimationDown(a));
    let order: Vec<_> = animations(&app).iter().map(|x| x.ctn_id).collect();
    assert_eq!(order, [b, a]);
    app.perform_action(ActionId::Undo);
    let order: Vec<_> = animations(&app).iter().map(|x| x.ctn_id).collect();
    assert_eq!(order, [a, b]);

    frame(&mut app);
    press(&mut app, StudioHit::AnimationRow(1));
    assert_eq!(app.ui.anim_selected, 1);
    assert_eq!(app.ui.selected_shape_id, Some(second));
    app.perform_action(ActionId::AnimMoveUp);
    assert_eq!(animations(&app)[0].ctn_id, b);
    app.perform_action(ActionId::Undo);

    frame(&mut app);
    press(&mut app, StudioHit::AnimationEdit(a));
    let mut d = take_dialog(&mut app);
    assert_eq!(d.target_id, Some(a));
    set(&mut d, "duration_ms", "1200");
    theme_prefs::submit_dialog(&mut app, &d)?;
    let list = animations(&app);
    assert_eq!(
        (list.len(), list[0].ctn_id, list[0].duration_ms),
        (2, a, 1200)
    );
    assert_eq!(list[0].class, AnimationClass::Emphasis);

    // The drawer has focus after a click: Up, Down and Delete work on rows.
    frame(&mut app);
    press(&mut app, StudioHit::AnimationRow(0));
    key(&mut app, KeyCode::Down);
    assert_eq!(app.ui.anim_selected, 1);
    key(&mut app, KeyCode::Delete);
    assert_eq!(animations(&app).len(), 1);
    app.perform_action(ActionId::Undo);
    frame(&mut app);
    press(&mut app, StudioHit::AnimationDelete(b));
    assert_eq!(animations(&app).len(), 1);

    app.read_only = true;
    app.perform_action(ActionId::AnimDelete);
    let t = toast(&mut app);
    assert!(t.contains("read-only"), "{t}");
    assert_eq!(animations(&app).len(), 1);
    Ok(())
}

fn save_deck(app: &mut StudioApp, path: &Path) -> Result<()> {
    app.session.save_as(path, SaveOptions::default())?;
    Ok(())
}

#[test]
fn merge_compare_and_split_through_their_dialogs() -> Result<()> {
    let dir = tempdir()?;
    let source = dir.path().join("source.pptx");
    let mut other = deck_with(3)?;
    save_deck(&mut other, &source)?;

    let mut app = StudioApp::blank(false, false)?;
    app.perform_action(ActionId::MergeDeck);
    let mut d = take_dialog(&mut app);
    assert_eq!(d.kind, DialogKind::MergeDeck);
    set(&mut d, "source", source.to_str().unwrap());
    set(&mut d, "slides", "2-3");
    theme_prefs::submit_dialog(&mut app, &d)?;
    assert_eq!(app.session.deck().slides().len(), 3);
    app.perform_action(ActionId::Undo);
    assert_eq!(app.session.deck().slides().len(), 1);
    set(&mut d, "slides", "");
    set(&mut d, "at", "1");
    theme_prefs::submit_dialog(&mut app, &d)?;
    assert_eq!(app.session.deck().slides().len(), 4);
    set(&mut d, "slides", "9");
    assert!(theme_prefs::submit_dialog(&mut app, &d).is_err());

    // Compare works without writes and opens a summary.
    app.read_only = true;
    app.perform_action(ActionId::DiffDeck);
    let mut d = take_dialog(&mut app);
    set(&mut d, "target", source.to_str().unwrap());
    theme_prefs::submit_dialog(&mut app, &d)?;
    let result = take_dialog(&mut app);
    assert_eq!(
        (result.kind, result.payload_tag.as_str()),
        (DialogKind::DiffDeck, "result")
    );
    assert!(result
        .subtitle
        .as_deref()
        .unwrap_or_default()
        .contains("removed"));
    assert!(!result.text("summary").is_empty());
    theme_prefs::submit_dialog(&mut app, &result)?;

    // Split refuses read-only sessions and writes nothing.
    let out = dir.path().join("out");
    fs::create_dir(&out)?;
    app.perform_action(ActionId::SplitDeck);
    let t = toast(&mut app);
    assert!(t.contains("read-only"), "{t}");
    app.read_only = false;
    app.perform_action(ActionId::SplitDeck);
    let mut d = take_dialog(&mut app);
    set(&mut d, "dir", out.to_str().unwrap());
    set(&mut d, "mode", "1");
    set(&mut d, "ranges", "1-2; 3-4");
    app.read_only = true;
    assert!(theme_prefs::submit_dialog(&mut app, &d).is_err());
    assert_eq!(fs::read_dir(&out)?.count(), 0);
    app.read_only = false;
    theme_prefs::submit_dialog(&mut app, &d)?;
    for (name, slides) in [("part_01.pptx", 2), ("part_02.pptx", 2)] {
        let part = PptxDeck::open(out.join(name))?;
        assert_eq!(part.slides().len(), slides, "{name}");
    }
    let err = theme_prefs::submit_dialog(&mut app, &d).unwrap_err();
    assert!(err.to_string().contains("already exists"), "{err}");
    set(&mut d, "mode", "0");
    let each = dir.path().join("each");
    fs::create_dir(&each)?;
    set(&mut d, "dir", each.to_str().unwrap());
    theme_prefs::submit_dialog(&mut app, &d)?;
    assert_eq!(fs::read_dir(&each)?.count(), 4);

    app.read_only = true;
    app.perform_action(ActionId::MergeDeck);
    assert!(matches!(app.ui.edit_mode, EditMode::Normal));
    let t = toast(&mut app);
    assert!(t.contains("read-only"), "{t}");
    Ok(())
}

#[test]
fn custom_shows_are_managed_and_played() -> Result<()> {
    let mut app = deck_with(3)?;
    let ids = slide_ids(&app);
    app.perform_action(ActionId::PlayCustomShow);
    assert!(app.ui.slideshow.is_none());
    assert!(!toast(&mut app).is_empty());
    let mut d = take_dialog(&mut app);
    assert_eq!(d.kind, DialogKind::CustomShows);
    set(&mut d, "name", "Short");
    set(&mut d, "slides", "1, 3");
    theme_prefs::submit_dialog(&mut app, &d)?;
    let shows = app.session.deck().custom_shows_full()?;
    assert_eq!(shows.len(), 1);
    assert_eq!(
        (shows[0].name.as_str(), shows[0].slide_ids.clone()),
        ("Short", vec![ids[0], ids[2]])
    );

    app.select_slide_by_index(1);
    app.perform_action(ActionId::PlayCustomShow);
    let show = app.ui.slideshow.as_ref().expect("slideshow started");
    assert_eq!(
        show.custom_show_slides.as_deref(),
        Some(&[ids[0], ids[2]][..])
    );
    assert_eq!(show.custom_show_name.as_deref(), Some("Short"));
    assert_eq!(show.slide_index, 0);
    app.exit_slideshow();

    app.perform_action(ActionId::ManageCustomShows);
    let mut d = take_dialog(&mut app);
    assert!(d
        .subtitle
        .as_deref()
        .unwrap_or_default()
        .contains("Short: 1, 3"));
    set(&mut d, "show", "1");
    set(&mut d, "slides", "2");
    theme_prefs::submit_dialog(&mut app, &d)?;
    let shows = app.session.deck().custom_shows_full()?;
    assert_eq!(
        (shows[0].name.as_str(), shows[0].slide_ids.clone()),
        ("Short", vec![ids[1]])
    );
    set(&mut d, "action", "1");
    theme_prefs::submit_dialog(&mut app, &d)?;
    assert!(app.session.deck().custom_shows_full()?.is_empty());
    app.perform_action(ActionId::Undo);
    assert_eq!(app.session.deck().custom_shows_full()?.len(), 1);
    Ok(())
}

#[test]
fn theme_variant_writes_only_changed_slots() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let sid = slide_id(&app);
    let theme = |app: &StudioApp| app.session.deck().slide_resolved(sid).unwrap().slide.theme;
    let before = theme(&app);
    app.perform_action(ActionId::EditThemeVariant);
    let mut d = take_dialog(&mut app);
    assert_eq!(d.kind, DialogKind::ThemeVariant);
    let accent = before.colors.get("accent1").unwrap();
    assert_eq!(
        d.text("accent1"),
        format!("#{:02X}{:02X}{:02X}", accent.r, accent.g, accent.b)
    );
    theme_prefs::submit_dialog(&mut app, &d)?;
    let t = toast(&mut app);
    assert!(t.contains("Nothing changed"), "{t}");

    set(&mut d, "accent1", "#FF0000");
    set(&mut d, "+mj-lt", "Georgia");
    theme_prefs::submit_dialog(&mut app, &d)?;
    let after = theme(&app);
    let c = after.colors.get("accent1").unwrap();
    assert_eq!((c.r, c.g, c.b), (255, 0, 0));
    assert_eq!(
        after.fonts.get("+mj-lt").map(String::as_str),
        Some("Georgia")
    );
    assert_eq!(after.colors.get("dk1"), before.colors.get("dk1"));
    app.perform_action(ActionId::Undo);
    assert_eq!(
        theme(&app).colors.get("accent1"),
        before.colors.get("accent1")
    );

    set(&mut d, "accent2", "not a color");
    assert!(theme_prefs::submit_dialog(&mut app, &d).is_err());
    app.read_only = true;
    app.perform_action(ActionId::EditThemeVariant);
    assert!(matches!(app.ui.edit_mode, EditMode::Normal));
    Ok(())
}

/// The smallest bytes the media sniffer reads as an MP4 video.
const MP4: &[u8] = b"\0\0\0\x18ftypisom\0\0\x02\0isommp41\0\0\0\x08free";

#[test]
fn media_inserts_shows_in_the_inspector_and_extracts_without_launching() -> Result<()> {
    let dir = tempdir()?;
    let clip = dir.path().join("My clip.mp4");
    fs::write(&clip, MP4)?;
    let mut app = StudioApp::blank(false, false)?;
    app.perform_action(ActionId::InsertMedia);
    let mut d = take_dialog(&mut app);
    assert_eq!(d.kind, DialogKind::Custom("insert_media"));
    set(&mut d, "file", clip.to_str().unwrap());
    popovers::apply_dialog(&mut app, d, false)?;
    let id = app.ui.selected_shape_id.expect("media shape selected");
    let shapes = app.session.deck().shapes(slide_id(&app))?;
    let shape = shapes.iter().find(|s| s.id == id).unwrap();
    let ShapeKind::Picture {
        media: Some(media), ..
    } = &shape.kind
    else {
        panic!("{id} is not media")
    };
    assert_eq!(
        (media.kind, media.mime.as_deref()),
        (MediaKind::Video, Some("video/mp4"))
    );

    // The inspector offers playback; the test never presses it.
    app.perform_action(ActionId::ToggleFormatDrawer);
    frame(&mut app);
    let play = find(&app, StudioHit::MediaPlay(id));
    let panel = app
        .layout
        .right_drawer_overlay
        .unwrap_or(app.layout.right_drawer);
    assert!(panel.contains((play.x, play.y).into()));
    assert!(text_frame(&mut app).contains("Play in OS player"));

    let out = theme_prefs::extract_media(&mut app, id)?;
    assert_eq!(fs::read(&out)?, MP4);
    let name = out.file_name().unwrap().to_str().unwrap();
    assert_eq!(name, format!("{id}-My_clip.mp4"));
    assert!(!out.starts_with(dir.path()));
    let again = theme_prefs::extract_media(&mut app, id)?;
    assert_eq!(again.parent(), out.parent());

    assert_eq!(
        theme_prefs::media_file_name(7, "../../evil name.exe", "ppt/media/media1.mp4", None),
        "7-evil_name.mp4"
    );
    assert_eq!(
        theme_prefs::media_file_name(7, "", "ppt/media/x.exe", Some("audio/mpeg")),
        "7-media.mp3"
    );
    assert_eq!(
        theme_prefs::media_file_name(7, "a/b\\c:d", "ppt/media/x.exe", None),
        "7-c_d.bin"
    );

    app.perform_action(ActionId::InsertRect);
    let rect = app.ui.selected_shape_id.unwrap();
    assert!(theme_prefs::extract_media(&mut app, rect).is_err());
    assert!(theme_prefs::play_media_shape(&mut app, rect).is_err());
    theme_prefs::cleanup_temp_media(&mut app);
    assert!(!out.exists());

    app.read_only = true;
    app.perform_action(ActionId::InsertMedia);
    assert!(matches!(app.ui.edit_mode, EditMode::Normal));
    let t = toast(&mut app);
    assert!(t.contains("read-only"), "{t}");
    Ok(())
}

#[test]
fn inspector_without_selection_reaches_theme_variants_and_transitions() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    app.perform_action(ActionId::ToggleFormatDrawer);
    frame(&mut app);
    let text = text_frame(&mut app);
    assert!(text.contains("Theme colors & fonts") && text.contains("Transitions ›"));
    Ok(())
}

#[test]
fn ribbon_saves_only_the_changed_preference() -> Result<()> {
    use ActionId::*;
    if !isolated("ribbon_saves_only_the_changed_preference")? {
        return Ok(());
    }
    let path = theme_prefs::prefs_path();
    let mut app = StudioApp::blank(false, true)?;
    app.perform_action(ToggleSnap);
    assert!(!path.exists());
    app.persist_prefs = true;
    for action in [
        ToggleRulers,
        ToggleTheme,
        ToggleLang,
        ToggleSnap,
        ToggleGridlines,
        ToggleGuides,
        ToggleMouseCapture,
    ] {
        for existing in [false, true] {
            let mut expected = theme_prefs::Preferences::default();
            if existing {
                expected.default_zoom = 1.5;
                expected.comment_author = "Reviewer".into();
                theme_prefs::save(&expected, false)?;
            }
            theme_prefs::apply_to_app(&mut app, &expected);
            app.ui.zoom = 3.;
            app.ui.ko = action != ToggleLang; // Simulate --ko for unrelated toggles.
            app.perform_action(action);
            match action {
                ToggleRulers => expected.show_rulers = !expected.show_rulers,
                ToggleTheme => expected.theme_id.clone_from(&app.ui.theme_id),
                ToggleLang => expected.ko = true,
                ToggleSnap => expected.snap_enabled = !expected.snap_enabled,
                ToggleGridlines => expected.show_gridlines = !expected.show_gridlines,
                ToggleGuides => expected.show_guides = !expected.show_guides,
                ToggleMouseCapture => expected.mouse_capture = !expected.mouse_capture,
                _ => unreachable!(),
            }
            assert_eq!(
                theme_prefs::load(),
                expected,
                "{action:?}, existing={existing}"
            );
            fs::remove_file(&path)?;
        }
    }

    app.ui.ko = false;
    app.toasts.clear();
    fs::write(&path, "{")?;
    app.perform_action(ToggleSnap);
    assert_eq!(fs::read_to_string(path)?, "{");
    assert!(toast(&mut app).contains("Could not save preferences"));
    Ok(())
}

#[test]
fn theme_picker_reports_unwritable_preferences() -> Result<()> {
    if !isolated("theme_picker_reports_unwritable_preferences")? {
        return Ok(());
    }
    fs::write(theme_prefs::prefs_path().parent().unwrap(), b"blocked")?;
    let mut app = StudioApp::blank(false, true)?;
    app.persist_prefs = true;
    app.perform_action(ActionId::OpenThemePicker);
    key(&mut app, KeyCode::Enter);
    assert!(toast(&mut app).contains("Could not save preferences"));
    Ok(())
}

#[test]
fn theme_picker_previews_confirms_and_cancels() -> Result<()> {
    if !isolated("theme_picker_previews_confirms_and_cancels")? {
        return Ok(());
    }
    let mut app = StudioApp::blank(false, false)?;
    app.persist_prefs = true;
    let original = app.ui.theme_id.clone();
    app.perform_action(ActionId::OpenThemePicker);
    assert!(matches!(app.ui.edit_mode, EditMode::ThemePicker));
    frame(&mut app);
    find(&app, StudioHit::ThemePickerBackdrop);
    let current = app.theme_picker.as_ref().unwrap().selected;
    find(&app, StudioHit::ThemePickerRow(current));
    // The text view draws around the open picker and leaves it open.
    text_frame(&mut app);
    assert!(app.theme_picker.is_some());
    frame(&mut app);

    // Keys preview; Esc restores the first theme.
    key(&mut app, KeyCode::Down);
    if app.ui.theme_id == original {
        key(&mut app, KeyCode::Up);
    }
    assert_ne!(app.ui.theme_id, original);
    key(&mut app, KeyCode::Esc);
    assert_eq!(app.ui.theme_id, original);
    assert!(app.theme_picker.is_none() && matches!(app.ui.edit_mode, EditMode::Normal));

    // A click previews a row and a second click keeps it.
    app.perform_action(ActionId::OpenThemePicker);
    frame(&mut app);
    let selected = app.theme_picker.as_ref().unwrap().selected;
    let row = if selected == 0 { 1 } else { selected - 1 };
    press(&mut app, StudioHit::ThemePickerRow(row));
    let chosen = app.ui.theme_id.clone();
    assert_ne!(chosen, original);
    assert!(app.theme_picker.is_some());
    frame(&mut app);
    press(&mut app, StudioHit::ThemePickerRow(row));
    assert!(app.theme_picker.is_none());
    assert_eq!(app.ui.theme_id, chosen);
    assert_eq!(theme_prefs::load().theme_id, chosen);

    // The wheel previews and the backdrop cancels.
    app.perform_action(ActionId::OpenThemePicker);
    frame(&mut app);
    mouse(
        &mut app,
        MouseEventKind::ScrollDown,
        (AREA.width / 2, AREA.height / 2),
    );
    mouse(
        &mut app,
        MouseEventKind::ScrollUp,
        (AREA.width / 2, AREA.height / 2),
    );
    mouse(
        &mut app,
        MouseEventKind::ScrollUp,
        (AREA.width / 2, AREA.height / 2),
    );
    frame(&mut app);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), (0, 0));
    assert!(app.theme_picker.is_none());
    assert_eq!(app.ui.theme_id, chosen);

    // Read-only sessions preview and keep but never save.
    app.read_only = true;
    app.perform_action(ActionId::OpenThemePicker);
    key(&mut app, KeyCode::Down);
    if app.ui.theme_id == chosen {
        key(&mut app, KeyCode::Up);
    }
    let kept = app.ui.theme_id.clone();
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.ui.theme_id, kept);
    assert_eq!(theme_prefs::load().theme_id, chosen);
    Ok(())
}

#[test]
fn preferences_dialog_applies_and_saves_unless_read_only() -> Result<()> {
    if !isolated("preferences_dialog_applies_and_saves_unless_read_only")? {
        return Ok(());
    }
    let mut app = StudioApp::blank(false, false)?;
    app.persist_prefs = true;
    app.perform_action(ActionId::OpenPreferences);
    let mut d = take_dialog(&mut app);
    assert_eq!(d.kind, DialogKind::Preferences);
    set(&mut d, "ko", "on");
    set(&mut d, "ruler_unit", "1");
    set(&mut d, "show_gridlines", "on");
    set(&mut d, "default_zoom_fit", "off");
    set(&mut d, "default_zoom", "2");
    set(&mut d, "comment_author", "Reviewer");
    theme_prefs::submit_dialog(&mut app, &d)?;
    assert!(app.ui.ko && app.ui.show_gridlines && !app.ui.zoom_fit);
    assert_eq!(app.ui.zoom, 2.);
    assert_eq!(app.ui.comment_author, "Reviewer");
    let saved = theme_prefs::load();
    assert_eq!(saved, theme_prefs::from_app(&app));
    assert!(theme_prefs::prefs_path().exists());

    set(&mut d, "default_zoom", "x");
    assert!(theme_prefs::submit_dialog(&mut app, &d).is_err());

    let mut ro = StudioApp::blank(false, false)?;
    ro.persist_prefs = true;
    ro.read_only = true;
    ro.perform_action(ActionId::OpenPreferences);
    let mut d = take_dialog(&mut ro);
    set(&mut d, "comment_author", "Guest");
    theme_prefs::submit_dialog(&mut ro, &d)?;
    assert_eq!(ro.ui.comment_author, "Guest");
    let t = toast(&mut ro);
    assert!(t.contains("Applied for this session (read-only)"), "{t}");
    assert_eq!(theme_prefs::load(), saved);
    Ok(())
}
