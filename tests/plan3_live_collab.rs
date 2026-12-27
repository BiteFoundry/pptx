//! Live collaboration: automatic reload after an outside edit, what holds it back, and the loopback
//! bridge behind `pptx_inspect` `selection` and `pptx_edit` `goto`.
use anyhow::Result;
use axum::{body::Body, http::Request};
use bitefoundry_pptx::{
    CommentAnchor, PptxDeck, PptxEdit, ShapeKind, TextBody, TextParagraph, TextRun,
};
use bitefoundry_serve::studio_bridge::{fetch_selection, post_goto, StudioClientError};
use clap::CommandFactory;
use http_body_util::BodyExt;
use pptx_cli::{
    api,
    cli::{ui_flags, Cli},
    ops::PathScope,
    serve,
    session::{DeckSession, SaveOptions},
    studio::{
        clipboard::{paste_special, PasteMode},
        input::handle_event,
        live::StudioEvent,
        ActionId, DrawerKind, EditMode, StudioApp, StudioHit, ViewMode,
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
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        mpsc::{self, Receiver},
        LazyLock,
    },
    thread,
    time::{Duration, Instant},
};
use tempfile::{tempdir, TempDir};
use tower::ServiceExt;

const AREA: Rect = Rect::new(0, 0, 200, 48);
const WAIT: Duration = Duration::from_secs(5);
const LEFT: MouseButton = MouseButton::Left;

/// Every test and child process registers in this private directory.
static RUNTIME: LazyLock<TempDir> = LazyLock::new(|| {
    let dir = tempdir().unwrap();
    std::env::set_var("XDG_RUNTIME_DIR", dir.path());
    dir
});

/// A Studio with a saved deck: slides 256 to 258, a text box on each, comments A, B and C on 256
/// and D on 258.
struct Rig {
    dir: TempDir,
    path: PathBuf,
    app: StudioApp,
    events: Receiver<StudioEvent>,
    edits: usize,
}

fn comment(slide_id: u32, text: &str) -> PptxEdit {
    PptxEdit::AddComment {
        slide_id,
        author: "Ada".into(),
        text: text.into(),
        anchor: CommentAnchor::Slide,
    }
}

fn run(root: &Path, op: &str, args: Value) {
    let scope = PathScope::new(Some(root)).unwrap();
    api::execute(&scope, op, &args, 32000).unwrap_or_else(|e| panic!("{op}: {e}"));
}

fn rig(bridge: bool) -> Rig {
    LazyLock::force(&RUNTIME);
    let dir = tempdir().unwrap();
    let text = |slide_id: u32, text: &str| {
        json!({"op":"shape","action":"add","slide_id":slide_id,"text":text,
            "xfrm":{"off_x":914400,"off_y":914400,"ext_cx":3657600,"ext_cy":914400}})
    };
    run(dir.path(), "new", json!({"path":"deck.pptx"}));
    let edits = json!([{"op":"slide","action":"add"},{"op":"slide","action":"add"},
        text(256, "Alpha"), text(256, "Beta"), text(257, "Gamma"), text(258, "Delta")]);
    run(
        dir.path(),
        "edit",
        json!({"path":"deck.pptx","edits":edits}),
    );
    let path = dir.path().join("deck.pptx");
    outside(
        &path,
        &[
            comment(256, "A"),
            comment(256, "B"),
            comment(256, "C"),
            comment(258, "D"),
        ],
    );
    let mut app = StudioApp::new(DeckSession::open(&path).unwrap(), false, false);
    let (sender, events) = mpsc::channel();
    app.go_live(sender, bridge);
    app.settle();
    frame(&mut app);
    Rig {
        dir,
        path,
        app,
        events,
        edits: 0,
    }
}

/// Another program edits the file.
fn outside(path: &Path, edits: &[PptxEdit]) {
    let mut other = DeckSession::open(path).unwrap();
    other.apply_edits(edits, &Default::default()).unwrap();
    other.save(SaveOptions::default()).unwrap();
}

/// Draw like the event loop does. The text view paints most hits of the pixel view, much faster in
/// debug builds.
fn frame(app: &mut StudioApp) {
    let backend = ratatui::backend::TestBackend::new(AREA.width, AREA.height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|f| app.draw_text(f).unwrap()).unwrap();
    app.frame_drawn();
}

/// Comment pins, the zoom slider and font warnings exist only here.
fn pixels(app: &mut StudioApp) {
    app.render_pixel_rgba(AREA, (4, 8)).unwrap();
}

fn key(app: &mut StudioApp, code: KeyCode, mods: Mods) {
    handle_event(app, Event::Key(KeyEvent::new(code, mods)), AREA);
    frame(app);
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

fn cell_of(app: &StudioApp, hit: StudioHit) -> (u16, u16) {
    let r = app.hits.find_rect(|h| *h == hit);
    let r = r.unwrap_or_else(|| panic!("no hit for {hit:?}"));
    (r.y..r.bottom())
        .flat_map(|y| (r.x..r.right()).map(move |x| (x, y)))
        .find(|&(x, y)| app.hits.hit(x, y) == Some(hit))
        .unwrap_or_else(|| panic!("{hit:?} is covered"))
}

fn click(app: &mut StudioApp, hit: StudioHit) {
    if matches!(hit, StudioHit::CanvasCommentPin(_)) {
        pixels(app);
    }
    let at = cell_of(app, hit);
    mouse(app, MouseEventKind::Down(LEFT), at, Mods::NONE);
    mouse(app, MouseEventKind::Up(LEFT), at, Mods::NONE);
    frame(app);
}

/// An empty spot of the slide canvas.
fn click_canvas(app: &mut StudioApp) {
    let c = app.layout.canvas;
    let at = (c.right() - 2, c.bottom() - 2);
    mouse(app, MouseEventKind::Down(LEFT), at, Mods::NONE);
    mouse(app, MouseEventKind::Up(LEFT), at, Mods::NONE);
    frame(app);
}

fn boxes(app: &StudioApp, slide_id: u32) -> Vec<u32> {
    let shapes = app.session.deck().shapes(slide_id).unwrap();
    (shapes.iter())
        .filter(|s| s.placeholder.is_none() && matches!(s.kind, ShapeKind::Shape { .. }))
        .map(|s| s.id)
        .collect()
}

fn comments(app: &StudioApp, slide_id: u32) -> Vec<String> {
    let list = app.session.deck().comments(slide_id).unwrap();
    list.into_iter().map(|c| c.text).collect()
}

fn comment_id(app: &StudioApp, i: usize) -> String {
    app.session.deck().comments(256).unwrap()[i].id.clone()
}

fn picked(app: &StudioApp) -> Option<usize> {
    let d = app.right_drawer.as_ref()?;
    d.row_selected.then_some(d.selected)
}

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

impl Rig {
    /// Edit the notes of slide 258 outside and deliver the watcher's report.
    fn outside_note(&mut self) -> bool {
        self.edits += 1;
        let body = body(&format!("note {}", self.edits));
        outside(
            &self.path,
            &[PptxEdit::SetNotes {
                slide_id: 258,
                body,
            }],
        );
        self.app.receive(StudioEvent::ExternalChange);
        self.app.settle();
        self.up_to_date()
    }

    fn up_to_date(&self) -> bool {
        let disk = PptxDeck::from_bytes(fs::read(&self.path).unwrap(), Default::default()).unwrap();
        self.app.session.deck().package().source_bytes() == disk.package().source_bytes()
    }

    /// An outside edit waits and a goto is refused, without touching the selection.
    fn held(&mut self, why: &str) {
        assert!(self.app.has_active_interaction(), "{why}");
        assert!(!self.app.dirty, "{why}: save first");
        let before = self.app.ui.selected_slide_id;
        let reason = match self.app.ui.slideshow {
            Some(_) => "slideshow",
            None => "active_interaction",
        };
        assert!(!self.outside_note(), "{why}: reloaded");
        assert!(self.app.external_changed, "{why}");
        assert_eq!(
            self.goto(json!({"slide_id":257})),
            Err(reason.into()),
            "{why}"
        );
        assert_eq!(self.app.ui.selected_slide_id, before, "{why}");
    }

    /// The waiting edit loads without any further input.
    fn free(&mut self, why: &str) {
        assert!(!self.app.has_active_interaction(), "{why}");
        self.app.settle();
        assert!(self.up_to_date() && !self.app.external_changed, "{why}");
        assert!(self.outside_note(), "{why}: idle reload");
        frame(&mut self.app);
    }

    /// Run a blocking client call while this thread plays the event loop.
    fn serve<T: Send + 'static>(&mut self, call: impl FnOnce() -> T + Send + 'static) -> T {
        let client = thread::spawn(call);
        let until = Instant::now() + WAIT;
        while !client.is_finished() && Instant::now() < until {
            if let Ok(ev) = self.events.recv_timeout(Duration::from_millis(5)) {
                self.app.receive(ev);
                self.app.settle();
                frame(&mut self.app);
            }
        }
        client.join().unwrap()
    }

    fn goto(&mut self, target: Value) -> std::result::Result<Value, String> {
        if !self.registered() {
            self.live_bridge();
        }
        let path = self.path.clone();
        let reply = self.serve(move || post_goto("pptx", &path, &target));
        reply.map_err(|e| match e {
            StudioClientError::Rejected { code, .. } => code,
            e => e.to_string(),
        })
    }

    fn registered(&self) -> bool {
        fetch_selection("pptx", &self.path).is_ok()
    }

    fn live_bridge(&mut self) {
        let (sender, events) = mpsc::channel();
        self.app.go_live(sender, true);
        self.events = events;
    }

    fn save(&mut self) {
        self.app.perform_action(ActionId::Save);
        assert!(!self.app.dirty, "{}", toast(&mut self.app));
        self.app.toasts.clear();
        frame(&mut self.app);
    }
}

fn body(text: &str) -> TextBody {
    let run = TextRun {
        text: text.into(),
        ..Default::default()
    };
    TextBody {
        paragraphs: vec![TextParagraph {
            runs: vec![run],
            ..Default::default()
        }],
        ..Default::default()
    }
}

#[test]
fn an_idle_studio_reloads_within_300_ms_and_keeps_its_place() -> Result<()> {
    let mut r = rig(false);
    r.app.select_slide(257);
    r.app.ui.zoom_fit = false;
    r.app.ui.zoom = 1.75;
    let id = boxes(&r.app, 257)[0];
    r.app.ui.selected_shape_id = Some(id);
    // An open drawer without a focused field does not hold the reload back.
    r.app.perform_action(ActionId::ToggleFormatDrawer);
    let mut best = WAIT;
    for n in 0..5 {
        while r.events.recv_timeout(Duration::from_millis(400)).is_ok() {}
        let body = body(&format!("round {n}"));
        outside(
            &r.path,
            &[PptxEdit::SetNotes {
                slide_id: 258,
                body,
            }],
        );
        let saved = Instant::now();
        while !r.up_to_date() {
            let ev = r.events.recv_timeout(WAIT)?;
            r.app.receive(ev);
            r.app.settle();
        }
        best = best.min(saved.elapsed());
    }
    assert!(best <= Duration::from_millis(300), "{best:?}");
    assert_eq!(r.app.current_slide_id(), Some(257));
    assert_eq!(r.app.ui.selected_shape_id, Some(id));
    assert!(r.app.ui.zoom == 1.75 && !r.app.ui.zoom_fit && !r.app.external_changed);
    assert_eq!(
        r.app.right_drawer.as_ref().unwrap().kind,
        DrawerKind::Format
    );
    // The sorter stays open, and a deleted slide gives way to its neighbor.
    r.app.perform_action(ActionId::ViewSlideSorter);
    outside(&r.path, &[PptxEdit::DeleteSlide { slide_id: 257 }]);
    r.app.receive(StudioEvent::ExternalChange);
    assert!(r.app.settle());
    assert_eq!(r.app.current_slide_id(), Some(258));
    assert_eq!(r.app.ui.view_mode, ViewMode::SlideSorter);
    Ok(())
}

#[test]
fn unsaved_edits_get_a_banner_with_reload_and_keep() -> Result<()> {
    let mut r = rig(false);
    let id = boxes(&r.app, 256)[0];
    let edit = PptxEdit::SetText {
        slide_id: 256,
        shape_id: id,
        text: body("\u{378}\u{379}"),
    };
    r.app.apply_deck_edits(&[edit], None)?;
    pixels(&mut r.app);
    r.app.toasts.clear();
    let banner = |app: &StudioApp| app.frame_view().toast.map_or(String::new(), |t| t.0);
    assert!(banner(&r.app).contains("no font"), "{}", banner(&r.app));
    assert!(!r.outside_note());
    assert!(banner(&r.app).contains("[R]") && banner(&r.app).contains("[K]"));

    // While text is typed the keys are text.
    r.app.perform_action(ActionId::EditNotes);
    key(&mut r.app, Char('k'), Mods::NONE);
    key(&mut r.app, Char('r'), Mods::NONE);
    assert_eq!(r.app.draft, "kr");
    key(&mut r.app, Esc, Mods::NONE);
    assert!(r.app.external_changed && r.app.dirty);
    // So is the first letter of a comment.
    r.app.perform_action(ActionId::ToggleReviewDrawer);
    frame(&mut r.app);
    key(&mut r.app, Char('k'), Mods::NONE);
    assert_eq!(r.app.right_drawer.as_ref().unwrap().query, "k");
    r.app.perform_action(ActionId::ToggleReviewDrawer);

    key(&mut r.app, Char('k'), Mods::NONE);
    assert!(!r.app.external_changed && r.app.dirty);
    r.app.receive(StudioEvent::ExternalChange);
    r.app.settle();
    assert!(!r.app.external_changed, "the same version stays dismissed");
    r.app.toasts.clear();
    r.app.perform_action(ActionId::Save);
    assert!(r.app.dirty && toast(&mut r.app).contains("source changed on disk"));
    assert!(!r.outside_note());
    assert!(r.app.external_changed, "a newer version asks again");

    // A file that does not open leaves the deck, its edits and undo alone.
    let good = fs::read(&r.path)?;
    fs::write(&r.path, b"half a file")?;
    let epoch = r.app.deck_epoch;
    for code in [Char('r'), Enter] {
        key(&mut r.app, code, Mods::NONE);
    }
    assert!(r.app.dirty && r.app.session.can_undo() && r.app.deck_epoch == epoch);
    assert!(!toast(&mut r.app).is_empty());
    fs::write(&r.path, good)?;
    for code in [Char('r'), Enter] {
        key(&mut r.app, code, Mods::NONE);
    }
    assert!(!r.app.dirty && !r.app.external_changed && r.up_to_date());

    // The same for an automatic reload, which the next good version ends.
    fs::write(&r.path, b"half a file")?;
    r.app.receive(StudioEvent::ExternalChange);
    r.app.settle();
    assert!(r.app.external_changed && r.app.session.deck().slides().len() == 3);
    run(r.dir.path(), "new", json!({"path":"other.pptx"}));
    fs::copy(r.dir.path().join("other.pptx"), &r.path)?;
    r.app.receive(StudioEvent::ExternalChange);
    r.app.settle();
    assert_eq!(r.app.session.deck().slides().len(), 1);
    Ok(())
}

#[test]
fn modal_and_pointer_work_holds_reloads_until_it_ends() {
    let mut r = rig(true);
    let mut check = |why: &str, start: &dyn Fn(&mut StudioApp), end: &dyn Fn(&mut StudioApp)| {
        start(&mut r.app);
        frame(&mut r.app);
        r.held(why);
        end(&mut r.app);
        frame(&mut r.app);
        r.free(why);
    };
    let esc = |app: &mut StudioApp| key(app, Esc, Mods::NONE);
    let action = |a: ActionId| move |app: &mut StudioApp| app.perform_action(a);
    check(
        "delete slide question",
        &action(ActionId::DeleteSlide),
        &esc,
    );
    check("palette", &action(ActionId::OpenPalette), &esc);
    check("table grid", &action(ActionId::InsertTableGrid), &esc);
    check("title", &action(ActionId::EditTitle), &esc);
    check("help", &action(ActionId::OpenHelp), &esc);
    check("key tips", &action(ActionId::ToggleKeyTips), &esc);
    check("find", &action(ActionId::FindText), &esc);
    let on_box = |a: ActionId| {
        move |app: &mut StudioApp| {
            app.ui.selected_shape_id = Some(boxes(app, 256)[0]);
            app.perform_action(a);
        }
    };
    check("font list", &on_box(ActionId::FontFamily), &esc);
    check("format painter", &on_box(ActionId::FormatPainter), &esc);
    check("slideshow", &action(ActionId::PlayFromStart), &esc);
    let slide = |app: &StudioApp| cell_of(app, StudioHit::FilmstripSlide(256));
    check(
        "pressed slide",
        &|app| mouse(app, MouseEventKind::Down(LEFT), slide(app), Mods::NONE),
        &|app| mouse(app, MouseEventKind::Up(LEFT), slide(app), Mods::NONE),
    );
    check(
        "zoom drag",
        &|app| {
            pixels(app);
            let at = cell_of(app, StudioHit::StatusZoomSlider);
            mouse(app, MouseEventKind::Down(LEFT), at, Mods::NONE);
        },
        &|app| {
            handle_event(app, Event::FocusLost, AREA);
            handle_event(app, Event::FocusGained, AREA);
        },
    );
    check("finished title", &action(ActionId::EditTitle), &|app| {
        key(app, Enter, Mods::NONE);
        if app.dirty {
            app.perform_action(ActionId::Undo);
        }
    });
}

#[test]
fn a_cut_slide_waits_for_its_paste_but_a_copy_does_not() -> Result<()> {
    let ids = |app: &StudioApp| -> Vec<u32> {
        app.session
            .deck()
            .slides()
            .iter()
            .map(|s| s.slide_id)
            .collect()
    };
    let mut r = rig(true);
    key(&mut r.app, Char('c'), Mods::CONTROL);
    r.free("copied slide");
    key(&mut r.app, Char('x'), Mods::CONTROL);
    r.held("cut slide");
    key(&mut r.app, Esc, Mods::NONE);
    r.free("cancelled cut");
    key(&mut r.app, Char('x'), Mods::CONTROL);
    key(&mut r.app, Char('c'), Mods::CONTROL);
    r.free("copy after cut");

    key(&mut r.app, Char('x'), Mods::CONTROL);
    key(&mut r.app, PageDown, Mods::NONE);
    r.app.settle();
    assert_eq!(r.app.current_slide_id(), Some(257));
    key(&mut r.app, Char('v'), Mods::CONTROL);
    assert_eq!(ids(&r.app), [257, 256, 258]);
    assert!(!r.app.has_active_interaction(), "{}", toast(&mut r.app));
    r.save();
    r.free("pasted slide");

    // Pasting only its text, or other text, ends the move too.
    let plain = |app: &mut StudioApp| paste_special(app, PasteMode::PlainText).unwrap();
    let typed = |app: &mut StudioApp| {
        handle_event(app, Event::Paste("Typed".into()), AREA);
    };
    for paste in [&plain as &dyn Fn(&mut StudioApp), &typed] {
        let mut r = rig(true);
        key(&mut r.app, Char('x'), Mods::CONTROL);
        key(&mut r.app, PageDown, Mods::NONE);
        assert!(r.app.has_active_interaction());
        paste(&mut r.app);
        assert_eq!(boxes(&r.app, 257).len(), 2);
        r.save();
        r.free("pasted text");
        assert!(r.goto(json!({"slide_id":258})).is_ok());
    }

    // Another document never inherits the move, even one with an equal slide.
    let mut app = StudioApp::blank(false, false)?;
    key(&mut app, Char('x'), Mods::CONTROL);
    assert!(app.has_active_interaction());
    app.perform_action(ActionId::NewDeck);
    assert!(!app.has_active_interaction());
    Ok(())
}

#[test]
fn text_pasted_into_an_editor_ends_a_slide_move() {
    let terminal = |app: &mut StudioApp| {
        handle_event(app, Event::Paste("Typed".into()), AREA);
    };
    let ctrl_v = |app: &mut StudioApp| key(app, Char('v'), Mods::CONTROL);
    for (why, notes, paste) in [
        (
            "terminal, shape",
            false,
            &terminal as &dyn Fn(&mut StudioApp),
        ),
        ("Ctrl+V, shape", false, &ctrl_v),
        ("terminal, notes", true, &terminal),
        ("Ctrl+V, notes", true, &ctrl_v),
    ] {
        let mut r = rig(true);
        key(&mut r.app, Char('x'), Mods::CONTROL);
        key(&mut r.app, PageDown, Mods::NONE);
        if notes {
            r.app.perform_action(ActionId::EditNotes);
        } else {
            key(&mut r.app, Tab, Mods::NONE);
            key(&mut r.app, F(2), Mods::NONE);
        }
        assert!(
            matches!(r.app.ui.edit_mode, EditMode::InlineText { .. }),
            "{why}"
        );
        let before = r.app.draft.clone();
        paste(&mut r.app);
        assert_ne!(r.app.draft, before, "{why}");
        key(&mut r.app, Char('s'), Mods::CONTROL);
        assert!(!r.app.dirty, "{why}: {}", toast(&mut r.app));
        r.free(why);
        assert!(r.goto(json!({"slide_id":258})).is_ok(), "{why}");
    }
}

const LINK: &str = "https://example.com/plan";

/// Cut slide 257, whose text is `LINK`, and show slide 256.
fn cut_link_slide(r: &mut Rig) {
    let edit = PptxEdit::SetText {
        slide_id: 257,
        shape_id: boxes(&r.app, 257)[0],
        text: body(LINK),
    };
    r.app.apply_deck_edits(&[edit], None).unwrap();
    r.save();
    r.app.select_slide(257);
    key(&mut r.app, Char('x'), Mods::CONTROL);
    r.app.select_slide(256);
    assert!(r.app.has_active_interaction());
}

/// The two ways to paste `LINK` after `cut_link_slide`.
fn paste_link(app: &mut StudioApp, terminal: bool) {
    if terminal {
        handle_event(app, Event::Paste(LINK.into()), AREA);
        frame(app);
    } else {
        key(app, Char('v'), Mods::CONTROL);
    }
}

#[test]
fn a_link_pasted_into_the_hyperlink_address_ends_a_slide_move() {
    for terminal in [true, false] {
        let mut r = rig(true);
        cut_link_slide(&mut r);
        let id = boxes(&r.app, 256)[0];
        r.app.ui.selected_shape_id = Some(id);
        r.app.perform_action(ActionId::InsertHyperlink);
        // The choice of the link type takes no text.
        paste_link(&mut r.app, terminal);
        key(&mut r.app, Tab, Mods::NONE);
        paste_link(&mut r.app, terminal);
        let EditMode::Dialog(d) = &r.app.ui.edit_mode else {
            panic!("no dialog: {}", toast(&mut r.app));
        };
        assert_eq!(d.text("url"), LINK, "terminal: {terminal}");
        key(&mut r.app, Enter, Mods::NONE);
        assert!(matches!(r.app.ui.edit_mode, EditMode::Normal));
        let shapes = r.app.session.deck().shapes(256).unwrap();
        let shape = shapes.iter().find(|s| s.id == id).unwrap();
        assert!(format!("{:?}", shape.kind).contains(LINK));
        r.save();
        r.free("saved link");
        assert!(r.goto(json!({"slide_id":258})).is_ok());
    }
}

#[test]
fn text_pasted_into_any_field_ends_a_slide_move() {
    type Read = fn(&StudioApp) -> String;
    let draft: Read = |app| app.draft.clone();
    let drawer: Read = |app| app.right_drawer.as_ref().unwrap().query.clone();
    let fields: [(ActionId, Read); 9] = [
        (ActionId::OpenPalette, |app| match &app.ui.edit_mode {
            EditMode::Palette(p) => p.query.clone(),
            _ => String::new(),
        }),
        (ActionId::OpenDeck, draft),
        (ActionId::SaveAs, draft),
        (ActionId::EditSizePos, draft),
        (ActionId::ExportPdf, |app| match &app.ui.edit_mode {
            EditMode::Export(e) => e.output_path.clone(),
            _ => String::new(),
        }),
        (ActionId::OpenThemePicker, |app| {
            let picker = app.theme_picker.as_ref();
            picker.map_or(String::new(), |p| p.query.clone())
        }),
        (ActionId::FindText, |app| app.ui.find.query.clone()),
        (ActionId::ReplaceText, |app| app.ui.find.replace.clone()),
        (ActionId::ToggleReviewDrawer, drawer),
    ];
    for (action, read) in fields {
        for terminal in [true, false] {
            let why = format!("{action:?}, terminal: {terminal}");
            let mut r = rig(true);
            cut_link_slide(&mut r);
            let open = |app: &mut StudioApp| {
                app.ui.selected_shape_id = Some(boxes(app, 256)[0]);
                // F4 on a shape opens one line of numbers, the ribbon a dialog.
                match action {
                    ActionId::EditSizePos => key(app, F(4), Mods::NONE),
                    _ => app.perform_action(action),
                }
                if action == ActionId::ReplaceText {
                    key(app, Tab, Mods::NONE);
                }
                frame(app);
            };
            // Neither opening and closing the field nor an empty line ends the move.
            open(&mut r.app);
            handle_event(&mut r.app, Event::Paste("\n".into()), AREA);
            key(&mut r.app, Esc, Mods::NONE);
            r.held(&why);
            open(&mut r.app);
            paste_link(&mut r.app, terminal);
            let text = read(&r.app);
            assert!(text.contains(LINK), "{why}: {text:?}");
            key(&mut r.app, Esc, Mods::NONE);
            if action == ActionId::OpenThemePicker {
                // The first Esc cleared the filter.
                key(&mut r.app, Esc, Mods::NONE);
            }
            r.free(&why);
            assert!(r.goto(json!({"slide_id":258})).is_ok(), "{why}");
        }
    }
}

#[test]
fn an_ignored_paste_keeps_a_slide_move() {
    for action in [
        ActionId::DeleteSlide,
        ActionId::OpenHelp,
        ActionId::PlayFromCurrent,
    ] {
        for terminal in [true, false] {
            let why = format!("{action:?}, terminal: {terminal}");
            let mut r = rig(true);
            key(&mut r.app, Char('x'), Mods::CONTROL);
            key(&mut r.app, PageDown, Mods::NONE);
            r.app.perform_action(action);
            if action == ActionId::DeleteSlide {
                assert!(matches!(r.app.ui.edit_mode, EditMode::Confirm(_)));
            }
            paste_link(&mut r.app, terminal);
            key(&mut r.app, Esc, Mods::NONE);
            assert!(matches!(r.app.ui.edit_mode, EditMode::Normal), "{why}");
            assert!(r.app.ui.slideshow.is_none(), "{why}");
            r.held(&why);
            key(&mut r.app, Char('v'), Mods::CONTROL);
            let slides = r.app.session.deck().slides();
            let ids: Vec<u32> = slides.iter().map(|s| s.slide_id).collect();
            assert_eq!(ids, [257, 256, 258], "{why}");
            assert!(!r.app.has_active_interaction(), "{why}");
        }
    }
}

#[test]
fn format_and_selection_drawers_hold_only_a_focused_item() {
    let mut r = rig(true);
    r.app.ui.selected_shape_id = Some(boxes(&r.app, 256)[0]);
    key(&mut r.app, Char('1'), Mods::CONTROL);
    r.free("open Format drawer");
    let tabs = |app: &mut StudioApp| (0..5).for_each(|_| key(app, Tab, Mods::NONE));
    tabs(&mut r.app);
    assert!(r.app.ui.format_focus > 0);
    r.held("focused format item");
    key(&mut r.app, Char('1'), Mods::CONTROL);
    assert!(r.app.right_drawer.is_none() && r.app.ui.format_focus == 0);
    r.free("closed Format drawer");

    // Clicking a value edits it, the first Esc keeps the item, and the canvas lets it go.
    r.app.ui.selected_shape_id = Some(boxes(&r.app, 256)[0]);
    key(&mut r.app, Char('1'), Mods::CONTROL);
    let field = (1..80).find(|&i| {
        let hit = StudioHit::FormatField(i);
        if r.app.hits.find_rect(|h| *h == hit).is_none() {
            return false;
        }
        click(&mut r.app, hit);
        if r.app.ui.format_editing {
            return true;
        }
        key(&mut r.app, Esc, Mods::NONE);
        if r.app.dirty {
            r.app.perform_action(ActionId::Undo);
        }
        r.app.cancel_inline_edit();
        r.app.ui.selected_shape_id = Some(boxes(&r.app, 256)[0]);
        if r.app.right_drawer.is_none() {
            key(&mut r.app, Char('1'), Mods::CONTROL);
        }
        frame(&mut r.app);
        false
    });
    let field = field.expect("an editable format value");
    r.held("format value");
    key(&mut r.app, Esc, Mods::NONE);
    assert!(!r.app.ui.format_editing && r.app.ui.format_focus == field);
    r.held("format item after Esc");
    click_canvas(&mut r.app);
    assert!(r.app.right_drawer.is_some() && r.app.ui.format_focus == 0);
    r.free("canvas click");

    r.app.perform_action(ActionId::ToggleSelectionPane);
    r.held("Selection drawer");
    key(&mut r.app, Esc, Mods::NONE);
    assert_eq!(
        r.app.right_drawer.as_ref().unwrap().kind,
        DrawerKind::Selection
    );
    r.free("Selection drawer after Esc");
}

#[test]
fn review_rows_hold_from_pick_to_reset() {
    use StudioHit::*;
    let mut r = rig(true);
    r.app.perform_action(ActionId::ToggleReviewDrawer);
    frame(&mut r.app);
    r.free("open Review drawer");
    for (toggle, name) in [
        (CommentFilterToggle, "filter"),
        (CommentScopeToggle, "scope"),
    ] {
        click(&mut r.app, ModalItem(1));
        assert_eq!(picked(&r.app), Some(1));
        r.held(name);
        click(&mut r.app, toggle);
        r.free(name);
        click(&mut r.app, toggle);
    }
    key(&mut r.app, Down, Mods::NONE);
    r.held("comment picked by key");
    click_canvas(&mut r.app);
    r.free("canvas after a comment");

    // A pin gives focus back to the open drawer, and Delete removes that comment only.
    click(&mut r.app, CanvasCommentPin(1));
    assert_eq!(picked(&r.app), Some(1));
    r.held("comment pin");
    r.app.receive(StudioEvent::ExternalChange);
    key(&mut r.app, Delete, Mods::CONTROL);
    assert_eq!(comments(&r.app, 256), ["A", "C"]);
    r.app.perform_action(ActionId::Undo);
    assert_eq!(comments(&r.app, 256), ["A", "B", "C"]);

    // Moving to a slide without comments drops the pick.
    click(&mut r.app, ModalItem(1));
    let c = r.app.layout.canvas;
    mouse(
        &mut r.app,
        MouseEventKind::ScrollDown,
        (c.x + c.width / 2, c.y + 5),
        Mods::NONE,
    );
    frame(&mut r.app);
    assert_eq!(
        (r.app.current_slide_id(), picked(&r.app)),
        (Some(257), None)
    );
    r.free("slide without comments");

    // A new comment is picked, and removing the last row leaves nothing picked.
    r.app.select_slide(256);
    frame(&mut r.app);
    click(&mut r.app, ModalInput);
    handle_event(&mut r.app, Event::Paste("New".into()), AREA);
    r.app.settle();
    key(&mut r.app, Enter, Mods::NONE);
    assert_eq!(picked(&r.app), Some(3));
    r.save();
    r.held("new comment");
    r.app.perform_action(ActionId::ToggleReviewDrawer);
    r.free("closed Review drawer");
    r.app.perform_action(ActionId::ToggleReviewDrawer);
    frame(&mut r.app);
    click(&mut r.app, ModalItem(3));
    key(&mut r.app, Delete, Mods::CONTROL);
    assert_eq!((comments(&r.app, 256).len(), picked(&r.app)), (3, None));
    r.save();
    r.free("deleted last row");
}

#[test]
fn a_pin_hidden_by_the_filter_picks_and_deletes_nothing() {
    use StudioHit::*;
    let mut r = rig(true);
    for i in [0, 1] {
        let resolve = PptxEdit::ResolveComment {
            slide_id: 256,
            id: comment_id(&r.app, i),
            resolved: true,
        };
        r.app.apply_deck_edits(&[resolve], None).unwrap();
    }
    r.save();
    r.app.perform_action(ActionId::ToggleReviewDrawer);
    frame(&mut r.app);
    click(&mut r.app, CommentFilterToggle);
    let shape = boxes(&r.app, 256)[0];
    let all = boxes(&r.app, 256).len();
    for reload in [false, true] {
        click(&mut r.app, CanvasCommentPin(2));
        assert_eq!(picked(&r.app), Some(0), "C is the only listed row");
        r.app.ui.selected_shape_id = Some(shape);
        click(&mut r.app, CanvasCommentPin(1));
        assert_eq!((picked(&r.app), r.app.ui.selected_shape_id), (None, None));
        if reload {
            r.free("hidden pin");
        }
        key(&mut r.app, Delete, Mods::CONTROL);
        assert_eq!(comments(&r.app, 256).len(), 3);
        assert_eq!(boxes(&r.app, 256).len(), all);
    }
    assert_eq!(
        r.goto(json!({"slide_id":257})),
        Ok(json!({"slide_id":257,"shape_id":null}))
    );
}

#[test]
fn a_comment_draft_survives_the_canvas_and_stays_with_its_comment() {
    use StudioHit::*;
    let open = |r: &mut Rig| {
        r.app.perform_action(ActionId::ToggleReviewDrawer);
        frame(&mut r.app);
        click(&mut r.app, CommentEdit(1));
        key(&mut r.app, Char('x'), Mods::NONE);
    };
    let query = |app: &StudioApp| app.right_drawer.as_ref().unwrap().query.clone();
    let mut r = rig(true);
    open(&mut r);
    r.held("comment draft");
    key(&mut r.app, Esc, Mods::NONE);
    assert_eq!((picked(&r.app), query(&r.app)), (Some(1), String::new()));
    r.held("comment after its draft");
    key(&mut r.app, Esc, Mods::NONE);
    r.free("closed by the second Esc");

    // The canvas releases the hold and keeps the draft; returning picks B again.
    open(&mut r);
    click_canvas(&mut r.app);
    r.free("canvas during a draft");
    assert_eq!(query(&r.app), "Bx");
    click(&mut r.app, ModalInput);
    assert_eq!(picked(&r.app), Some(1));
    r.held("draft again");
    r.app.receive(StudioEvent::ExternalChange);
    key(&mut r.app, Enter, Mods::NONE);
    assert_eq!(comments(&r.app, 256), ["A", "Bx", "C"]);

    // B vanishes outside while the user is on the canvas.
    let mut r = rig(true);
    open(&mut r);
    click_canvas(&mut r.app);
    let id = comment_id(&r.app, 1);
    outside(&r.path, &[PptxEdit::DeleteComment { slide_id: 256, id }]);
    r.app.receive(StudioEvent::ExternalChange);
    r.app.settle();
    frame(&mut r.app);
    r.app.ui.selected_shape_id = Some(boxes(&r.app, 256)[0]);
    click(&mut r.app, ModalInput);
    assert_eq!(picked(&r.app), None);
    for (code, mods) in [
        (Delete, Mods::CONTROL),
        (Enter, Mods::CONTROL),
        (Char('r'), Mods::CONTROL),
        (Enter, Mods::NONE),
    ] {
        r.app.toasts.clear();
        key(&mut r.app, code, mods);
        assert!(toast(&mut r.app).contains("Comment not found"), "{code:?}");
        assert_eq!(
            (comments(&r.app, 256).len(), query(&r.app).as_str()),
            (2, "Bx")
        );
    }
    key(&mut r.app, Esc, Mods::NONE);
    r.free("cancelled orphan draft");
    let shapes = boxes(&r.app, 256).len();
    key(&mut r.app, Delete, Mods::CONTROL);
    assert_eq!(
        (comments(&r.app, 256).len(), boxes(&r.app, 256).len()),
        (2, shapes)
    );

    // Another row picked on purpose keeps working next to the orphan draft.
    let mut r = rig(true);
    open(&mut r);
    click(&mut r.app, CommentAuthorEdit);
    click_canvas(&mut r.app);
    click(&mut r.app, ModalInput);
    assert_eq!(picked(&r.app), None, "the author name is no comment");
    click(&mut r.app, ModalItem(2));
    key(&mut r.app, Delete, Mods::CONTROL);
    assert_eq!(comments(&r.app, 256), ["A", "B"]);
}

#[test]
fn undo_drops_picks_whose_comment_or_slide_is_gone() {
    use StudioHit::*;
    // Deck-wide, undoing X moves D into its row.
    let mut r = rig(false);
    r.app.perform_action(ActionId::ToggleReviewDrawer);
    frame(&mut r.app);
    click(&mut r.app, CommentScopeToggle);
    r.app.apply_deck_edits(&[comment(256, "X")], None).unwrap();
    frame(&mut r.app);
    click(&mut r.app, CommentEdit(3));
    key(&mut r.app, Char('x'), Mods::NONE);
    assert_eq!(picked(&r.app), Some(3));
    key(&mut r.app, Char('z'), Mods::CONTROL);
    assert_eq!((comments(&r.app, 256).len(), picked(&r.app)), (3, None));
    r.app.toasts.clear();
    key(&mut r.app, Delete, Mods::CONTROL);
    assert!(toast(&mut r.app).contains("Comment not found"));
    assert_eq!(comments(&r.app, 258), ["D"]);
    key(&mut r.app, Esc, Mods::NONE);
    assert!(!r.app.has_active_interaction());
    // A deck-wide pick survives a slide change.
    click(&mut r.app, ModalItem(1));
    r.app.select_slide(258);
    assert_eq!(picked(&r.app), Some(1));

    // Slide-wide, undoing a duplicate returns to another slide.
    let mut r = rig(false);
    r.app.perform_action(ActionId::ToggleReviewDrawer);
    r.app.select_slide(258);
    r.app.perform_action(ActionId::DuplicateSlide);
    let copy = r.app.current_slide_id().unwrap();
    assert!(copy > 258);
    r.app.right_drawer.as_mut().unwrap().row_selected = true;
    key(&mut r.app, Char('z'), Mods::CONTROL);
    assert_ne!(r.app.current_slide_id(), Some(copy));
    assert_eq!(picked(&r.app), None);
}

#[test]
fn undo_keeps_the_picked_comment_when_its_row_moves() {
    use StudioHit::*;
    let mut r = rig(false);
    outside(&r.path, &[comment(258, "E")]);
    r.app.receive(StudioEvent::ExternalChange);
    r.app.settle();
    r.app.perform_action(ActionId::ToggleReviewDrawer);
    frame(&mut r.app);
    click(&mut r.app, CommentScopeToggle);
    r.app.apply_deck_edits(&[comment(256, "X")], None).unwrap();
    frame(&mut r.app);
    // A, B, C, X, D, E: edit X, then pick D.
    click(&mut r.app, CommentEdit(3));
    key(&mut r.app, Char('x'), Mods::NONE);
    click(&mut r.app, ModalItem(4));
    assert_eq!(picked(&r.app), Some(4));
    key(&mut r.app, Char('z'), Mods::CONTROL);
    assert_eq!(comments(&r.app, 256), ["A", "B", "C"]);
    assert_eq!(picked(&r.app), Some(3), "D moved up a row");
    r.app.perform_action(ActionId::Redo);
    assert_eq!(picked(&r.app), Some(4), "and down again");
    r.app.perform_action(ActionId::Undo);
    key(&mut r.app, Delete, Mods::CONTROL);
    assert_eq!(comments(&r.app, 258), ["E"]);
    assert_eq!(picked(&r.app), None, "D is gone");
}

#[test]
fn the_wheel_picks_a_comment_only_when_it_moves_the_highlight() {
    let mut r = rig(true);
    let many: Vec<_> = (0..60)
        .map(|i| comment(257, &format!("Note {i}")))
        .collect();
    r.app.apply_deck_edits(&many, None).unwrap();
    r.save();
    r.app.select_slide(257);
    r.app.perform_action(ActionId::ToggleReviewDrawer);
    frame(&mut r.app);
    let area = r.app.layout.right_drawer;
    let at = (area.x + area.width / 2, area.y + area.height / 2);
    let mut last = 0;
    for _ in 0..6 {
        mouse(&mut r.app, MouseEventKind::ScrollDown, at, Mods::NONE);
        frame(&mut r.app);
        last = r.app.right_drawer.as_ref().unwrap().selected;
        assert_eq!(picked(&r.app), (last > 0).then_some(last));
    }
    assert!(last > 0);
    r.held("scrolled comments");
}

#[test]
fn transitions_and_animations_hold_a_picked_row() {
    use StudioHit::*;
    let mut r = rig(true);
    r.app.perform_action(ActionId::ToggleTransitionsDrawer);
    frame(&mut r.app);
    r.free("open Transitions drawer");
    key(&mut r.app, Down, Mods::NONE);
    r.held("focused transition");
    click_canvas(&mut r.app);
    r.free("canvas after a transition");
    r.app.perform_action(ActionId::ToggleTransitionsDrawer);

    let ids = boxes(&r.app, 256);
    let animate = |id: &u32| json!({"op":"slide","action":"animation","slide_id":256,"shape_id":id,"preset":"fade"});
    let edits: Vec<_> = ids.iter().map(animate).collect();
    assert_eq!(edits.len(), 2);
    run(
        r.dir.path(),
        "edit",
        json!({"path":"deck.pptx","edits":edits}),
    );
    r.app.receive(StudioEvent::ExternalChange);
    r.app.settle();
    r.app.perform_action(ActionId::ToggleAnimationsDrawer);
    frame(&mut r.app);
    r.free("open Animations drawer");
    let order = |app: &StudioApp| -> Vec<u32> {
        let list = app.session.deck().slide_animations(256).unwrap();
        list.iter().map(|a| a.target_shape_id).collect()
    };
    let ctn =
        |app: &StudioApp, i: usize| app.session.deck().slide_animations(256).unwrap()[i].ctn_id;
    click(&mut r.app, AnimationRow(0));
    r.held("picked animation");
    click_canvas(&mut r.app);
    r.free("canvas after an animation");
    let first = ctn(&r.app, 0);
    click(&mut r.app, AnimationDown(first));
    assert_eq!(
        (order(&r.app), picked(&r.app).is_some()),
        (vec![ids[1], ids[0]], true)
    );
    assert_eq!(r.app.ui.anim_selected, 1);
    r.save();
    r.held("moved animation");
    let last = ctn(&r.app, 1);
    click(&mut r.app, AnimationUp(last));
    assert_eq!((order(&r.app), r.app.ui.anim_selected), (ids.clone(), 0));
    for left in [1, 0] {
        assert!(r.app.has_active_interaction());
        key(&mut r.app, Delete, Mods::NONE);
        assert_eq!(order(&r.app).len(), left);
    }
    assert!(!r.app.has_active_interaction(), "an empty list has no row");
}

#[test]
fn master_sorter_and_slideshow_hide_the_selection_and_refuse_goto() {
    let mut r = rig(true);
    let kind = |r: &mut Rig| {
        r.app.settle();
        let shown = fetch_selection("pptx", &r.path).unwrap().selection;
        assert_eq!(shown, r.app.selection_snapshot().selection);
        shown
    };
    let target = json!({"slide_id":257});
    for (view, reason) in [
        (ActionId::ViewSlideMaster, "slide_master"),
        (ActionId::ViewSlideSorter, "slide_sorter"),
        (ActionId::PlayFromStart, "slideshow"),
    ] {
        r.app.perform_action(view);
        frame(&mut r.app);
        assert_eq!(kind(&mut r), json!({"kind":"none","reason":reason}));
        assert_eq!(r.goto(target.clone()), Err(reason.into()));
        assert_eq!(r.app.current_slide_id(), Some(256));
        if reason == "slideshow" {
            key(&mut r.app, Esc, Mods::NONE);
        }
        r.app.perform_action(ActionId::ViewNormal);
        assert_eq!(kind(&mut r)["kind"], "pptx_shapes");
    }
    // Shape IDs of the master never reach the slide.
    for close in [
        StudioHit::Action(ActionId::CloseMasterView),
        StudioHit::StatusViewMode(ViewMode::Normal),
    ] {
        r.app.perform_action(ActionId::ViewSlideMaster);
        r.app.ui.selected_shape_id = Some(2);
        r.app.manip.selected_ids = [2, 3].into();
        frame(&mut r.app);
        click(&mut r.app, close);
        assert_eq!(r.app.ui.view_mode, ViewMode::Normal);
        assert!(r.app.manip.selected_ids.is_empty() && r.app.ui.selected_shape_id.is_none());
        assert_eq!(kind(&mut r)["shape_ids"], json!([]));
    }
    // An outside edit keeps the master view open.
    r.app.perform_action(ActionId::ViewSlideMaster);
    assert!(r.outside_note());
    assert_eq!(r.app.ui.view_mode, ViewMode::SlideMaster);
}

#[test]
fn the_bridge_reads_the_selection_and_moves_to_real_targets_only() -> Result<()> {
    let mut r = rig(true);
    let ids = boxes(&r.app, 256);
    r.app.ui.selected_shape_id = Some(ids[0]);
    r.app.manip.selected_ids = ids.iter().copied().collect();
    r.app.settle();
    let shown = fetch_selection("pptx", &r.path)?;
    assert_eq!((shown.app.as_str(), shown.dirty), ("pptx", false));
    assert_eq!(
        Path::new(&shown.file).canonicalize()?,
        r.path.canonicalize()?
    );
    let want =
        json!({"kind":"pptx_shapes","slide_id":256,"shape_ids":ids,"text_preview":"Alpha\nBeta"});
    assert_eq!(shown.selection, want);

    let target = boxes(&r.app, 257)[0];
    for (payload, code) in [
        (json!({"slide_id":999}), "not_found"),
        (json!({"slide_id":257,"shape_id":9999}), "not_found"),
        (json!({"shape_id":2}), "invalid_target"),
        (json!({"slide_id":257,"shape_id":"2"}), "invalid_target"),
    ] {
        assert_eq!(r.goto(payload), Err(code.into()));
        assert_eq!(
            r.app.manip.selected_ids.len(),
            2,
            "a refused goto moves nothing"
        );
    }
    // Zoomed far in, the target is panned into view.
    r.app.ui.zoom_fit = false;
    r.app.ui.zoom = 6.;
    let payload = json!({"slide_id":257,"shape_id":target});
    assert_eq!(r.goto(payload.clone()), Ok(payload));
    assert_eq!(r.app.current_slide_id(), Some(257));
    assert_eq!(
        fetch_selection("pptx", &r.path)?.selection["shape_ids"],
        json!([target])
    );
    let [x, y] = r.app.viewport.pt_to_px([216., 108.]);
    let [cx, cy, cw, ch] = r.app.viewport.canvas_px;
    assert!((cx..cx + cw).contains(&x) && (cy..cy + ch).contains(&y));

    // A slide that exists only on disk is loaded first.
    run(
        r.dir.path(),
        "edit",
        json!({"path":"deck.pptx","edits":[{"op":"slide","action":"add"}]}),
    );
    assert_eq!(
        r.goto(json!({"slide_id":259}))
            .map(|v| v["slide_id"].clone()),
        Ok(json!(259))
    );
    assert_eq!(r.app.current_slide_id(), Some(259));
    r.app.perform_action(ActionId::NewSlide);
    r.app.settle();
    assert!(fetch_selection("pptx", &r.path)?.dirty);
    assert_eq!(r.goto(json!({"slide_id":256})), Err("dirty".into()));
    Ok(())
}

#[test]
fn goto_loads_a_version_dismissed_before_the_edits_were_undone() {
    let mut r = rig(true);
    r.app.apply_deck_edits(&[comment(256, "X")], None).unwrap();
    outside(&r.path, &[PptxEdit::DeleteSlide { slide_id: 257 }]);
    r.app.receive(StudioEvent::ExternalChange);
    r.app.settle();
    key(&mut r.app, Char('k'), Mods::NONE);
    assert_eq!(r.goto(json!({"slide_id":257})), Err("dirty".into()));
    r.app.perform_action(ActionId::Undo);
    assert!(!r.app.dirty && !r.app.external_changed && !r.up_to_date());
    assert_eq!(r.goto(json!({"slide_id":257})), Err("not_found".into()));
    assert!(r.up_to_date());
    assert_eq!(r.app.current_slide_id(), Some(256));
    assert!(r.goto(json!({"slide_id":258})).is_ok());
}

#[test]
fn goto_shows_the_shape_inside_a_group_or_moves_nothing() -> Result<()> {
    const PT: i64 = 12700;
    let mut r = rig(true);
    let square = |x: i64, y: i64| {
        json!({"op":"shape","action":"add","slide_id":257,"text":"S",
            "xfrm":{"off_x":x * PT,"off_y":y * PT,"ext_cx":40 * PT,"ext_cy":40 * PT}})
    };
    let edits = json!([square(20, 20), square(820, 420), square(3000, 3000)]);
    run(
        r.dir.path(),
        "edit",
        json!({"path":"deck.pptx","edits":edits}),
    );
    let deck = DeckSession::open(&r.path)?;
    let ids: Vec<u32> = (deck.deck().shapes(257)?.iter().rev().take(3))
        .map(|s| s.id)
        .collect();
    let [off, far, near] = ids[..] else { panic!() };
    // The group spans 20..860 by 20..460 and is halved, so its children keep their old numbers.
    outside(
        &r.path,
        &[PptxEdit::GroupShapes {
            slide_id: 257,
            shape_ids: vec![near, far],
        }],
    );
    let deck = DeckSession::open(&r.path)?;
    let shapes = deck.deck().shapes(257)?;
    let group = (shapes.iter())
        .find(|s| matches!(s.kind, ShapeKind::Group { .. }))
        .unwrap();
    let mut xfrm = group.raw_xfrm.unwrap();
    (xfrm.ext_cx, xfrm.ext_cy) = (420 * PT, 220 * PT);
    outside(
        &r.path,
        &[PptxEdit::MoveResizeRotateShape {
            slide_id: 257,
            shape_id: group.id,
            xfrm,
        }],
    );
    r.app.ui.zoom_fit = false;
    r.app.ui.zoom = 6.;
    for (id, [left, top]) in [(far, [420., 220.]), (near, [20., 20.])] {
        let payload = json!({"slide_id":257,"shape_id":id});
        assert_eq!(r.goto(payload.clone()), Ok(payload));
        let [cx, cy, cw, ch] = r.app.viewport.canvas_px;
        for corner in [[left, top], [left + 20., top + 20.]] {
            let [x, y] = r.app.viewport.pt_to_px(corner);
            assert!(
                (cx..=cx + cw).contains(&x) && (cy..=cy + ch).contains(&y),
                "{id}: {corner:?} is at {x},{y}"
            );
        }
        assert_eq!(r.app.ui.group_edit_id, Some(group.id));
    }
    // No pan reaches a shape this far off the slide.
    r.app.select_slide(256);
    let alpha = boxes(&r.app, 256)[0];
    r.app.ui.selected_shape_id = Some(alpha);
    let pan = r.app.ui.pan_pt;
    let payload = json!({"slide_id":257,"shape_id":off});
    assert_eq!(r.goto(payload), Err("not_visible".into()));
    assert_eq!(r.app.current_slide_id(), Some(256));
    assert_eq!(
        (r.app.ui.selected_shape_id, r.app.ui.pan_pt),
        (Some(alpha), pan)
    );
    Ok(())
}

#[test]
fn goto_in_text_view_moves_only_to_shapes_it_draws() -> Result<()> {
    const PT: i64 = 12700;
    let mut r = rig(true);
    let square = |x: i64, y: i64| {
        json!({"op":"shape","action":"add","slide_id":257,"text":"S",
            "xfrm":{"off_x":x * PT,"off_y":y * PT,"ext_cx":200 * PT,"ext_cy":100 * PT}})
    };
    let edits = json!([
        square(20, 300),
        square(300, 300),
        square(3000, 3000),
        square(3300, 3000)
    ]);
    run(
        r.dir.path(),
        "edit",
        json!({"path":"deck.pptx","edits":edits}),
    );
    let ids = boxes(&r.app, 257);
    let deck = DeckSession::open(&r.path)?;
    let new: Vec<u32> = (deck.deck().shapes(257)?.iter().map(|s| s.id))
        .filter(|id| !ids.contains(id))
        .collect();
    let [.., near, near2, off, off2] = new[..] else {
        panic!("{new:?}")
    };
    let group = |shape_ids| PptxEdit::GroupShapes {
        slide_id: 257,
        shape_ids,
    };
    outside(&r.path, &[group(vec![near, near2])]);
    outside(&r.path, &[group(vec![off, off2])]);
    r.app.receive(StudioEvent::ExternalChange);
    r.app.settle();
    key(&mut r.app, F(6), Mods::NONE);
    assert!(r.app.text_ui);

    let both = boxes(&r.app, 256);
    r.app.ui.selected_shape_id = Some(both[0]);
    r.app.manip.selected_ids = both.iter().copied().collect();
    let kept = |r: &Rig| {
        assert_eq!(r.app.current_slide_id(), Some(256));
        assert_eq!(r.app.ui.selected_shape_id, Some(both[0]));
        assert!(r.app.manip.selected_ids.iter().eq(&both));
        assert_eq!(r.app.ui.group_edit_id, None);
        let shown = fetch_selection("pptx", &r.path).unwrap().selection;
        assert_eq!(
            (&shown["slide_id"], &shown["shape_ids"]),
            (&json!(256), &json!(both))
        );
    };
    let to = |id: u32| json!({"slide_id":257,"shape_id":id});
    r.app.settle();
    for id in [off, off2] {
        // Refused at once, before any frame could show the other slide.
        assert_eq!(r.goto(to(id)), Err("not_visible".into()));
        kept(&r);
    }

    // The terminal shrinks between the move and its frame.
    let (path, target) = (r.path.clone(), to(near));
    let client = thread::spawn(move || post_goto("pptx", &path, &target));
    loop {
        let ev = r.events.recv_timeout(WAIT)?;
        let queued = matches!(ev, StudioEvent::Goto(_));
        r.app.receive(ev);
        if queued {
            break;
        }
    }
    r.app.settle();
    assert_eq!(r.app.current_slide_id(), Some(257));
    let mut tiny = ratatui::Terminal::new(ratatui::backend::TestBackend::new(20, 4))?;
    tiny.draw(|f| r.app.draw_text(f).unwrap())?;
    r.app.frame_drawn();
    let refused = client.join().unwrap();
    assert!(
        matches!(&refused, Err(StudioClientError::Rejected { code, .. }) if code == "not_visible"),
        "{refused:?}"
    );
    kept(&r);
    frame(&mut r.app);

    for id in [near, near2, ids[0]] {
        assert_eq!(r.goto(to(id)), Ok(to(id)));
        assert_eq!(r.app.current_slide_id(), Some(257));
        assert_eq!(r.app.ui.selected_shape_id, Some(id));
        cell_of(&r.app, StudioHit::CanvasShape(id));
    }
    Ok(())
}

#[test]
fn each_goto_is_answered_by_its_own_frame() {
    let mut r = rig(true);
    let clients = [257, 258].map(|slide| {
        let path = r.path.clone();
        let client = thread::spawn(move || post_goto("pptx", &path, &json!({"slide_id":slide})));
        loop {
            let ev = r.events.recv_timeout(WAIT).unwrap();
            let queued = matches!(ev, StudioEvent::Goto(_));
            r.app.receive(ev);
            if queued {
                break client;
            }
        }
    });
    let [first, second] = clients;
    for _ in 0..2 {
        r.app.settle();
        assert_eq!(r.app.current_slide_id(), Some(257));
    }
    thread::sleep(Duration::from_millis(100));
    assert!(!first.is_finished(), "answered before its frame");
    frame(&mut r.app);
    assert_eq!(first.join().unwrap().unwrap()["slide_id"], 257);
    assert_eq!(r.app.current_slide_id(), Some(257));
    r.app.settle();
    assert_eq!(r.app.current_slide_id(), Some(258));
    thread::sleep(Duration::from_millis(100));
    assert!(!second.is_finished(), "answered before its frame");
    frame(&mut r.app);
    assert_eq!(second.join().unwrap().unwrap()["slide_id"], 258);
}

#[test]
fn the_bridge_follows_the_open_file() -> Result<()> {
    fn entry(path: &Path) -> Option<Value> {
        let dir = fs::read_dir(RUNTIME.path().join("bitefoundry")).ok()?;
        let path = path.canonicalize().ok()?;
        dir.filter_map(|f| serde_json::from_slice(&fs::read(f.ok()?.path()).ok()?).ok())
            .find(|v: &Value| v["file_path"].as_str().map(Path::new) == Some(&path))
    }
    let type_path = |app: &mut StudioApp, path: &Path| {
        handle_event(app, Event::Paste(path.display().to_string()), AREA);
        key(app, Enter, Mods::NONE);
    };
    let mut r = rig(true);
    let token = |path: &Path| entry(path).map(|v| v["token"].to_string());
    let first = token(&r.path).expect("registered");
    r.app.perform_action(ActionId::ToggleTextUi);
    r.app.perform_action(ActionId::ToggleTextUi);
    r.app.perform_action(ActionId::NewSlide);
    r.save();
    assert_eq!(
        token(&r.path),
        Some(first.clone()),
        "F6 and Save keep the bridge"
    );

    let copy = r.dir.path().join("copy.pptx");
    r.app.perform_action(ActionId::SaveAs);
    type_path(&mut r.app, &copy);
    assert_eq!(token(&r.path), None);
    let second = token(&copy).expect("Save As registers the copy");
    assert_ne!(first, second);

    // Asking for a new deck changes nothing until it is confirmed.
    r.app.perform_action(ActionId::NewSlide);
    for (answer, kept) in [(Esc, true), (Enter, false)] {
        r.app.perform_action(ActionId::NewDeck);
        assert!(matches!(r.app.ui.edit_mode, EditMode::Confirm(_)));
        key(&mut r.app, answer, Mods::NONE);
        assert_eq!(token(&copy) == Some(second.clone()), kept);
    }
    let gone = fetch_selection("pptx", &copy).unwrap_err().to_string();
    assert!(
        gone.starts_with("no_active_studio") && !gone.contains('\n'),
        "{gone}"
    );
    let new = r.dir.path().join("new.pptx");
    r.app.perform_action(ActionId::Save);
    type_path(&mut r.app, &new);
    let third = token(&new).expect("the first save registers");
    r.app.perform_action(ActionId::OpenDeck);
    type_path(&mut r.app, &r.path);
    let fourth = token(&r.path).expect("Open registers");
    assert!(token(&new).is_none() && fourth != first && fourth != third);
    drop(r.app);
    assert_eq!(token(&r.path), None);

    // Without the bridge the deck still reloads, wherever the flag stands.
    for (args, bridge) in [
        (&["pptx", "a.pptx"][..], true),
        (&["pptx", "open", "a.pptx"], true),
        (&["pptx", "--no-bridge", "a.pptx"], false),
        (&["pptx", "a.pptx", "--no-bridge"], false),
        (&["pptx", "--no-bridge", "open", "a.pptx"], false),
        (&["pptx", "open", "--no-bridge", "a.pptx"], false),
    ] {
        let flags = ui_flags(&Cli::command().try_get_matches_from(args)?)?;
        let mut r = rig(!flags.no_bridge);
        assert_eq!((r.registered(), entry(&r.path).is_some()), (bridge, bridge));
        assert!(r.outside_note(), "{args:?}");
    }
    Ok(())
}

fn message(tool: &str, args: Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":args}})
}

/// The reply over HTTP `/mcp` and stdio.
fn both(root: &Path, read_only: bool, max: usize, msg: &Value) -> [Value; 2] {
    let app = serve::router_with_budget(PathScope::new(Some(root)).unwrap(), read_only, max);
    let request = Request::post("/mcp")
        .header("host", "127.0.0.1:8080")
        .header("content-type", "application/json")
        .body(Body::from(msg.to_string()))
        .unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let http = runtime.block_on(async {
        let body = app.oneshot(request).await.unwrap().into_body();
        serde_json::from_slice(&body.collect().await.unwrap().to_bytes()).unwrap()
    });
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pptx"));
    cmd.arg("--root")
        .arg(root)
        .arg("--max-output-chars")
        .arg(max.to_string());
    if read_only {
        cmd.arg("--read-only");
    }
    let mut child = (cmd.arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()))
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{msg}").unwrap();
    let out = child.wait_with_output().unwrap();
    [http, serde_json::from_slice(&out.stdout).unwrap()]
}

#[test]
fn mcp_selection_and_goto_reach_the_open_studio() {
    let mut r = rig(true);
    let root = r.dir.path().to_path_buf();
    let id = boxes(&r.app, 256)[0];
    let text = body(&"Long \"quoted\" text. ".repeat(200));
    let edit = PptxEdit::SetText {
        slide_id: 256,
        shape_id: id,
        text,
    };
    r.app.apply_deck_edits(&[edit], None).unwrap();
    r.save();
    r.app.ui.selected_shape_id = Some(id);
    r.app.settle();
    let ask = |path: &str| message("pptx_inspect", json!({"op":"selection","path":path}));
    for (read_only, max) in [(false, 32000), (true, 600)] {
        for reply in both(&root, read_only, max, &ask("deck.pptx")) {
            let result = &reply["result"];
            assert_eq!(result["isError"], false, "{reply}");
            let text = result["content"][0]["text"].as_str().unwrap();
            assert!(text.chars().count() <= max);
            let shown = &result["structuredContent"];
            assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *shown);
            assert_eq!(shown["selection"]["slide_id"], 256);
            assert_eq!(shown["selection"]["shape_ids"], json!([id]));
            let preview = shown["selection"]["text_preview"].as_str().unwrap();
            assert_eq!(preview.ends_with('…'), max == 600, "{preview}");
            assert!(preview.starts_with("Long"));
        }
    }
    run(&root, "new", json!({"path":"closed.pptx"}));
    let outside = tempdir().unwrap();
    let elsewhere = outside.path().join("deck.pptx");
    fs::copy(&r.path, &elsewhere).unwrap();
    for (path, reason) in [
        ("closed.pptx", "no_active_studio"),
        (elsewhere.to_str().unwrap(), "path outside --root"),
    ] {
        for reply in both(&root, false, 32000, &ask(path)) {
            assert_eq!(reply["result"]["isError"], true);
            let error = &reply["result"]["structuredContent"]["error"]["message"];
            let error = error.as_str().unwrap();
            assert!(
                error.contains(reason) && error.lines().count() == 1,
                "{error}"
            );
        }
    }

    let go = |path: &str, ops: Value| message("pptx_edit", json!({"path":path,"ops":ops}));
    let op = |slide: u32| json!({"op":"goto","params":{"slide_id":slide}});
    let before = fs::read(&r.path).unwrap();
    for slide in [258, 257] {
        let (root, msg) = (root.clone(), go("deck.pptx", json!([op(slide)])));
        for reply in r.serve(move || both(&root, false, 32000, &msg)) {
            assert_eq!(
                reply["result"]["structuredContent"]["slide_id"], slide,
                "{reply}"
            );
        }
        assert_eq!(r.app.current_slide_id(), Some(slide));
    }
    let notes = json!({"op":"notes","action":"set","params":{"slide_id":256,"text":"x"}});
    for (msg, reason) in [
        (go("deck.pptx", json!([op(256), notes])), "only item"),
        (go("deck.pptx", json!([op(999)])), "not_found"),
        (go("closed.pptx", json!([op(256)])), "no_active_studio"),
        (
            go(elsewhere.to_str().unwrap(), json!([op(256)])),
            "path outside --root",
        ),
    ] {
        let root = root.clone();
        for reply in r.serve(move || both(&root, false, 32000, &msg)) {
            assert_eq!(reply["result"]["isError"], true, "{reply}");
            assert!(reply.to_string().contains(reason), "{reply}");
        }
    }
    let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
    for reply in both(&root, true, 32000, &list) {
        assert!(!reply.to_string().contains("goto") && reply.to_string().contains("selection"));
    }
    for reply in both(&root, true, 32000, &go("deck.pptx", json!([op(256)]))) {
        assert!(
            reply["result"]["structuredContent"]["slide_id"].is_null(),
            "{reply}"
        );
    }
    r.app.settle();
    assert_eq!(r.app.current_slide_id(), Some(257));
    assert_eq!(fs::read(&r.path).unwrap(), before, "goto never saves");
}
