use super::{
    input::InputOutcome,
    review_drawer::{clicked, navigate},
    selected_shape, ActionId, DrawerKind, StudioApp, StudioFrameView, StudioHit,
};
use crate::audit::{plain, AuditReport, Finding, SlideAudit};
use anyhow::{ensure, Context, Result};
use bitefoundry_pptx::{PptxDeck, ShapeKind};
use bitefoundry_tui_chrome::{wrap_plain_text, Editor};
use cosmic_text::{fontdb, FontSystem};
use ratatui::crossterm::event::{Event, KeyCode, MouseButton, MouseEventKind};
use std::{
    cell::{Cell, RefCell},
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc, Condvar, Mutex,
    },
    thread::JoinHandle,
};

/// (session_id, deck_epoch, package revision): one document revision, so
/// independent Studio instances on the same UI thread can share the painter.
type AuditKey = (u64, u64, u64);
type Outcome = std::result::Result<Arc<AuditReport>, String>;

fn audit_key(session_id: u64, deck_epoch: u64, deck: &PptxDeck) -> AuditKey {
    (session_id, deck_epoch, deck.package().revision())
}

struct Job {
    seq: u64,
    key: AuditKey,
    deck: PptxDeck,
    locale: String,
    /// (session_id, font_gen, font_part_epoch): the worker rebuilds its fonts when it changes.
    font_key: (u64, u64, u64),
    /// None before the UI loaded the OS fonts; the worker scans them itself.
    fontdb: Option<Arc<fontdb::Database>>,
}

#[derive(Default)]
struct WorkerState {
    pending: Option<Job>,
    result: Option<(AuditKey, Outcome)>,
    in_flight: Option<AuditKey>,
    shutdown: bool,
}

impl WorkerState {
    /// Whether `key` is queued, running or done and not yet taken.
    fn has(&self, key: AuditKey) -> bool {
        self.in_flight == Some(key)
            || self.pending.as_ref().is_some_and(|j| j.key == key)
            || self.result.as_ref().is_some_and(|(k, _)| *k == key)
    }
}

type Shared = Arc<(Mutex<WorkerState>, Condvar)>;

/// One audit thread per UI thread. Each request supersedes the one before it.
struct AsyncWorker {
    shared: Shared,
    latest: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl AsyncWorker {
    fn spawn() -> Self {
        let (shared, latest) = (Shared::default(), Arc::new(AtomicU64::new(0)));
        let (s, l) = (shared.clone(), latest.clone());
        let thread = Some(std::thread::spawn(move || work(&s, &l)));
        Self {
            shared,
            latest,
            thread,
        }
    }
}

impl Drop for AsyncWorker {
    fn drop(&mut self) {
        self.shared.0.lock().unwrap().shutdown = true;
        self.latest.fetch_add(1, Relaxed);
        self.shared.1.notify_one();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn work(shared: &Shared, latest: &AtomicU64) {
    let (lock, ready) = &**shared;
    let mut fonts: Option<((u64, u64, u64), FontSystem)> = None;
    loop {
        let job = {
            let mut s = lock.lock().unwrap();
            loop {
                if s.shutdown {
                    return;
                }
                if let Some(job) = s.pending.take() {
                    s.in_flight = Some(job.key);
                    break job;
                }
                s = ready.wait(s).unwrap();
            }
        };
        if fonts.as_ref().is_none_or(|(k, _)| *k != job.font_key) {
            let system = match &job.fontdb {
                Some(db) => FontSystem::new_with_locale_and_db(job.locale.clone(), (**db).clone()),
                None => FontSystem::new(),
            };
            fonts = Some((job.font_key, system));
        }
        let superseded = || latest.load(Relaxed) != job.seq;
        let fonts = &mut fonts.as_mut().unwrap().1;
        let out = SlideAudit::run_with_fonts(&job.deck, fonts, Some(&superseded));
        let mut s = lock.lock().unwrap();
        s.in_flight = None;
        let out = match out {
            Ok(Some(report)) => Ok(Arc::new(report)),
            Ok(None) => continue,
            Err(e) => Err(e.to_string()),
        };
        if !superseded() {
            s.result = Some((job.key, out));
        }
    }
}

thread_local! {
    static CACHE: RefCell<Option<(AuditKey, Outcome)>> = const { RefCell::new(None) };
    static ASYNC_MODE: Cell<bool> = const { Cell::new(false) };
    static WORKER: RefCell<Option<AsyncWorker>> = const { RefCell::new(None) };
}

/// The audit of this revision: run here unless async mode is on, where only
/// what the worker delivered counts and None means it is still pending.
fn report(session_id: u64, deck_epoch: u64, deck: &PptxDeck) -> Option<Outcome> {
    let key = audit_key(session_id, deck_epoch, deck);
    CACHE.with_borrow_mut(|cache| {
        if let Some((_, out)) = cache.as_ref().filter(|(k, _)| *k == key) {
            return Some(out.clone());
        }
        if ASYNC_MODE.get() {
            return None;
        }
        let out = SlideAudit::run(deck)
            .map(Arc::new)
            .map_err(|e| e.to_string());
        *cache = Some((key, out.clone()));
        Some(out)
    })
}

/// Audit on a worker thread instead of in the painter.
#[allow(dead_code)] // Stage 3C
pub(super) fn set_async_mode(enabled: bool) {
    ASYNC_MODE.set(enabled)
}

/// Queue an audit of the open revision on the worker.
#[allow(dead_code)] // Stage 3C
pub(super) fn request_async(app: &mut StudioApp) {
    let deck = app.session.deck();
    let key = audit_key(app.session_id, app.deck_epoch, deck);
    if CACHE.with_borrow(|c| c.as_ref().is_some_and(|(k, _)| *k == key)) {
        return;
    }
    let fonts = &mut app.fonts;
    WORKER.with_borrow_mut(|w| {
        let w = w.get_or_insert_with(AsyncWorker::spawn);
        let mut s = w.shared.0.lock().unwrap();
        if s.has(key) {
            return;
        }
        s.pending = Some(Job {
            seq: w.latest.fetch_add(1, Relaxed) + 1,
            key,
            deck: deck.clone(),
            locale: fonts.fonts.locale().into(),
            font_key: (app.session_id, fonts.font_gen(), app.font_part_epoch),
            fontdb: fonts.is_system_loaded().then(|| fonts.shared_db()),
        });
        w.shared.1.notify_one();
    });
}

/// Take a finished audit. True when it belongs to the open revision and the
/// drawer and status bar need a repaint; others are dropped.
#[allow(dead_code)] // Stage 3C
pub(super) fn poll_result(app: &StudioApp) -> bool {
    let done = WORKER.with_borrow(|w| w.as_ref()?.shared.0.lock().unwrap().result.take());
    let current = audit_key(app.session_id, app.deck_epoch, app.session.deck());
    match done {
        Some((k, out)) if k == current => {
            CACHE.set(Some((k, out)));
            true
        }
        _ => false,
    }
}

/// Whether the open revision's audit is still on its way.
#[allow(dead_code)] // Stage 3C
pub(super) fn is_pending(app: &StudioApp) -> bool {
    let key = audit_key(app.session_id, app.deck_epoch, app.session.deck());
    WORKER.with_borrow(|w| {
        w.as_ref()
            .is_some_and(|w| w.shared.0.lock().unwrap().has(key))
    })
}

/// Stop the worker and forget every report.
#[allow(dead_code)] // Stage 3C
pub(super) fn shutdown() {
    drop(WORKER.take());
    CACHE.set(None);
}

/// The one-step repair a finding offers. Only [QuickFix::FindToken] leaves the
/// deck untouched, so it alone stays available on a read-only deck.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickFix {
    AltText,
    FindToken,
    EditText,
    Hyperlink,
    EditTitle,
    EditNotes,
}

impl QuickFix {
    pub fn for_check(check: &str) -> Option<Self> {
        Some(match check {
            "missing_alt" => Self::AltText,
            "unreplaced_token" => Self::FindToken,
            "text_overflow" => Self::EditText,
            "broken_link" => Self::Hyperlink,
            "empty_slide" => Self::EditTitle,
            "missing_notes" => Self::EditNotes,
            _ => return None,
        })
    }

    pub fn mutates(self) -> bool {
        self != Self::FindToken
    }

    pub fn label(self, ko: bool) -> &'static str {
        let (en, kr) = match self {
            Self::AltText => ("Alt text", "대체 텍스트"),
            Self::FindToken => ("Find", "찾기"),
            Self::EditText => ("Edit text", "텍스트 편집"),
            Self::Hyperlink => ("Fix link", "링크 수정"),
            Self::EditTitle => ("Add title", "제목 추가"),
            Self::EditNotes => ("Add notes", "노트 추가"),
        };
        if ko {
            kr
        } else {
            en
        }
    }
}

/// The fix finding `index` offers in this session, if any.
pub fn quick_fix(view: &StudioFrameView<'_>, index: usize) -> Option<QuickFix> {
    let report = report(view.session_id, view.deck_epoch, view.deck)?.ok()?;
    let fix = QuickFix::for_check(report.findings.get(index)?.check)?;
    (!view.read_only || !fix.mutates()).then_some(fix)
}

fn jump(app: &mut StudioApp, finding: &Finding) {
    app.select_slide(finding.slide_id);
    app.ui.selected_shape_id = finding.shape_id;
    app.manip.selected_ids = finding.shape_id.into_iter().collect();
}

/// The first placeholder in `text` the audit's token check would flag.
fn token(text: &str) -> Option<String> {
    if let Some(start) = text.find("{{") {
        if let Some(len) = text[start..].find("}}") {
            return Some(text[start..start + len + 2].into());
        }
    }
    ["<TODO>", "TODO:", "TBD"]
        .into_iter()
        .find(|t| text.contains(t))
        .map(Into::into)
}

fn format_drawer(app: &mut StudioApp) {
    if app
        .right_drawer
        .as_ref()
        .is_none_or(|d| d.kind != DrawerKind::Format)
    {
        app.perform_action(ActionId::ToggleFormatDrawer)
    }
}

/// Jump to finding `index` and start its fix: the format drawer, an inline
/// editor, the link field or a search pre-filled with the placeholder.
pub fn apply_quick_fix(app: &mut StudioApp, index: usize) -> Result<()> {
    let Some(report) = report(app.session_id, app.deck_epoch, app.session.deck()) else {
        return Ok(());
    };
    let report = report.map_err(anyhow::Error::msg)?;
    let finding = report.findings.get(index).context("No such finding")?;
    let fix = QuickFix::for_check(finding.check).context(if app.ui.ko {
        "이 항목에는 빠른 수정이 없습니다"
    } else {
        "This finding has no quick fix"
    })?;
    ensure!(
        !(app.read_only && fix.mutates()),
        "writes disabled by --read-only"
    );
    if let Some(d) = app.right_drawer.as_mut() {
        d.selected = index
    }
    jump(app, finding);
    let slide_id = finding.slide_id;
    match fix {
        QuickFix::FindToken => {
            let deck = app.session.deck();
            let text = match finding.shape_id {
                Some(id) => match selected_shape(deck.shapes(slide_id)?, id).map(|s| s.kind) {
                    Some(ShapeKind::Shape { text: Some(b), .. }) => plain(&b),
                    _ => String::new(),
                },
                None => deck
                    .notes(slide_id)?
                    .map(|n| plain(&n.body))
                    .unwrap_or_default(),
            };
            let query = token(&text).unwrap_or_else(|| "{{".into());
            app.editor = Editor::new(app.ui.ime_hangul);
            app.editor.caret = query.len();
            let find = &mut app.ui.find;
            find.open = true;
            find.focused = true;
            find.focus_replace = false;
            find.query = query;
            app.find_refresh();
        }
        // Pictures take their alt text in the picture dialog.
        QuickFix::AltText
            if finding.shape_id.is_some_and(|id| {
                selected_shape(app.session.deck().shapes(slide_id).unwrap_or_default(), id)
                    .is_some_and(|s| matches!(s.kind, ShapeKind::Picture { .. }))
            }) =>
        {
            super::popovers::open_dialog(app, ActionId::CropPicture)?
        }
        QuickFix::AltText => format_drawer(app),
        QuickFix::EditText => {
            if app.begin_inline(slide_id, ActionId::InsertTextBox).is_err() {
                format_drawer(app)
            }
        }
        QuickFix::Hyperlink => app.execute(ActionId::InsertHyperlink, false)?,
        QuickFix::EditTitle => app.begin_inline(slide_id, ActionId::EditTitle)?,
        QuickFix::EditNotes => app.begin_inline(slide_id, ActionId::EditNotes)?,
    }
    Ok(())
}

pub(super) fn handle_event(app: &mut StudioApp, event: &Event) -> Option<InputOutcome> {
    if let Event::Mouse(m) = event {
        if m.kind == MouseEventKind::Down(MouseButton::Left) {
            if let Some(StudioHit::AuditQuickFix(i)) = app.hits.hit(m.column, m.row) {
                if let Err(e) = apply_quick_fix(app, i) {
                    app.toasts.error(e.to_string())
                }
                return Some(InputOutcome::Base);
            }
        }
    }
    let click = clicked(app, event);
    let key = match event {
        Event::Key(k) if matches!(k.code, KeyCode::Up | KeyCode::Down | KeyCode::Enter) => k.code,
        _ if click.is_some() => KeyCode::Enter,
        _ => return None,
    };
    match report(app.session_id, app.deck_epoch, app.session.deck()) {
        None => return Some(InputOutcome::Ignored),
        Some(Ok(report)) => {
            let drawer = app.right_drawer.as_mut()?;
            if let Some(index) = click {
                drawer.selected = index
            }
            navigate(&mut drawer.selected, report.findings.len(), key);
            if let Some(finding) = report.findings.get(drawer.selected) {
                jump(app, finding)
            }
        }
        Some(Err(e)) => app.toasts.error(e),
    }
    Some(InputOutcome::Base)
}

pub(super) fn findings(view: &StudioFrameView<'_>, width: usize) -> (String, Vec<(usize, String)>) {
    let ko = view.ui.ko;
    // Pending shows no rows, so no hit can reach a finding of another revision.
    let report = match report(view.session_id, view.deck_epoch, view.deck) {
        Some(Ok(report)) => report,
        Some(Err(e)) => return (e, vec![]),
        None => return ((if ko { "검사 중…" } else { "Auditing…" }).into(), vec![]),
    };
    let s = &report.summary;
    let (structural, fidelity) = (report.checks_run.len(), report.fidelity_checks_run.len());
    let summary = if ko {
        let full = format!(
            "구조 {structural} · 충실도 {fidelity} · 경고 {} · 정보 {}",
            s.warnings, s.info
        );
        if unicode_width::UnicodeWidthStr::width(full.as_str()) <= width {
            full
        } else {
            format!(
                "검사 {} · 경고 {} · 정보 {}",
                structural + fidelity,
                s.warnings,
                s.info
            )
        }
    } else {
        let full = format!(
            "Structural {structural} · Fidelity {fidelity} · {} warnings · {} info",
            s.warnings, s.info
        );
        if full.len() <= width {
            full
        } else {
            format!(
                "{structural}+{fidelity} · {} warn · {} info",
                s.warnings, s.info
            )
        }
    };
    let mut lines = vec![];
    for (i, f) in report.findings.iter().enumerate() {
        let severity = if f.severity == "info" { "[i]" } else { "[!]" };
        let label = if ko { "슬라이드" } else { "Slide" };
        let message = if ko {
            match f.check {
                "missing_notes" => "발표자 노트가 없습니다".into(),
                "empty_slide" => "표시할 내용이 없습니다".into(),
                "shape_off_slide" => "도형이 슬라이드 경계를 벗어납니다".into(),
                "missing_alt" => "설명이나 제목을 추가하세요".into(),
                "unreplaced_token" if f.message.ends_with("notes") => {
                    "노트에 미완성 자리 표시자가 있습니다".into()
                }
                "unreplaced_token" => "본문에 미완성 자리 표시자가 있습니다".into(),
                "text_overflow" => f
                    .message
                    .replace("Text height", "텍스트 높이")
                    .replace("pt exceeds the", "pt, 상자 높이")
                    .replace("pt inner box by", "pt, 초과량"),
                "low_contrast" => f
                    .message
                    .replace("Contrast", "명암비")
                    .replace("is below", "미달, 기준"),
                _ => f.message.clone(),
            }
        } else {
            f.message.clone()
        };
        let kind = match (report.fidelity_checks_run.iter().any(|c| c == f.check), ko) {
            (false, _) => "",
            (true, true) => " · 충실도",
            (true, false) => " · Fidelity",
        };
        lines.push((i, format!("{severity} {label} {}{kind}", f.slide_index + 1)));
        lines.extend(
            wrap_plain_text(&message, width)
                .into_iter()
                .map(|line| (i, line)),
        );
    }
    (summary, lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait(done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(120);
        while !done() {
            assert!(Instant::now() < deadline, "audit worker timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn async_audit_is_pending_until_its_revision_is_polled() -> Result<()> {
        shutdown();
        set_async_mode(true);
        let mut app = StudioApp::blank(false, false)?;
        app.read_only = true;
        let (summary, rows) = findings(&app.frame_view(), 60);
        assert_eq!((summary.as_str(), rows.len()), ("Auditing…", 0));
        assert!(quick_fix(&app.frame_view(), 0).is_none());
        request_async(&mut app);
        assert!(is_pending(&app));
        wait(|| poll_result(&app));
        assert!(!is_pending(&app));
        assert_ne!(findings(&app.frame_view(), 60).0, "Auditing…");
        // The audit of a revision the app has left is dropped.
        app.deck_epoch += 1;
        request_async(&mut app);
        app.deck_epoch += 1;
        wait(|| {
            WORKER.with_borrow(|w| {
                w.as_ref()
                    .unwrap()
                    .shared
                    .0
                    .lock()
                    .unwrap()
                    .result
                    .is_some()
            })
        });
        assert!(!poll_result(&app) && !is_pending(&app));
        assert_eq!(findings(&app.frame_view(), 60).0, "Auditing…");
        shutdown();
        set_async_mode(false);
        Ok(())
    }
}
