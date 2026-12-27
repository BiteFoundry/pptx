use super::{
    audit_drawer, canvas_edit,
    chrome::{columns, rows, trailing, Chrome},
    input::InputOutcome,
    ActionId, DrawerKind, EditMode, RightDrawerState, StudioApp, StudioFrameView, StudioHit,
    StudioUiState,
};
use crate::{
    index::{self, IndexStats, SearchHit, SearchMatchKind},
    session::DeckSession,
};
use anyhow::{ensure, Context, Result};
use bitefoundry_pixel_ui::{DrawCtx, UiFontRole};
use bitefoundry_pptx::{
    builtin_themes, CommentAnchor, CommentEntry, CommentFormat, PptxDeck, PptxEdit,
};
use bitefoundry_runtime::sanitize_terminal_inline as inline;
use bitefoundry_tui_chrome::{fill_surface, wrap_plain_text, Editor};
use bitefoundry_tui_mouse::HitMap;
use cosmic_text::Attrs;
use ratatui::{
    crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind},
    layout::{Margin, Rect},
    widgets::Block,
    Frame,
};
use std::{
    borrow::Cow,
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc,
};

pub(super) fn clicked(app: &StudioApp, event: &Event) -> Option<usize> {
    let Event::Mouse(m) = event else { return None };
    let rect = app
        .layout
        .right_drawer_overlay
        .unwrap_or(app.layout.right_drawer);
    if !rect.contains((m.column, m.row).into()) || m.kind != MouseEventKind::Down(MouseButton::Left)
    {
        return None;
    }
    match app.hits.hit(m.column, m.row) {
        Some(StudioHit::ModalItem(i)) => Some(i),
        _ => None,
    }
}

pub(super) fn navigate(selected: &mut usize, count: usize, key: KeyCode) {
    *selected = match key {
        KeyCode::Up => selected.saturating_sub(1),
        KeyCode::Down => selected.saturating_add(1),
        _ => *selected,
    }
    .min(count.saturating_sub(1));
}

fn files(app: &StudioApp) -> Result<Vec<SearchHit>> {
    let Some(db) = index::open_index_ro(&index::default_db_path())? else {
        return Ok(vec![]);
    };
    // Search the browsed folder, which defaults to the deck's or the --root.
    let root = files_root(app);
    let drawer = app.right_drawer.as_ref().unwrap();
    let height = app
        .layout
        .right_drawer_overlay
        .unwrap_or(app.layout.right_drawer)
        .height;
    Ok(index::quick_open(
        &db,
        &root,
        &drawer.query,
        drawer.selected.max(drawer.scroll) + usize::from(height.max(app.layout.canvas.height)) + 2,
    )?)
}

fn label(hit: &SearchHit, ko: bool) -> String {
    let kind = match hit.match_kind {
        SearchMatchKind::FileName => "파일",
        SearchMatchKind::Body => "본문",
        SearchMatchKind::Title => "제목",
        SearchMatchKind::Table => "표",
        SearchMatchKind::Notes => "노트",
        SearchMatchKind::Comment => "댓글",
    };
    match hit.slide_index {
        None if ko => format!("[파일] {}", hit.file_name),
        Some(i) if ko => format!(
            "[슬라이드 {} · {kind}] {} · {}",
            i + 1,
            hit.file_name,
            hit.snippet
        ),
        None => format!("[File] {}", hit.file_name),
        Some(index) => format!(
            "[Slide {} · {:?}] {} · {}",
            index + 1,
            hit.match_kind,
            hit.file_name,
            hit.snippet
        ),
    }
    .replace(['\n', '\r'], " ")
}

fn quick_open(app: &mut StudioApp, key: KeyCode) -> Result<()> {
    let drawer = app.right_drawer.as_mut().unwrap();
    navigate(&mut drawer.selected, usize::MAX, key);
    if key != KeyCode::Enter {
        drawer.file_hits.clear()
    }
    let hits = files(app)?;
    let drawer = app.right_drawer.as_mut().unwrap();
    drawer.selected = drawer.selected.min(hits.len().saturating_sub(1));
    if key == KeyCode::Enter {
        ensure!(
            !app.dirty,
            "{}",
            if app.ui.ko {
                "열기 전에 변경 내용을 저장하세요"
            } else {
                "Save changes before opening a deck"
            }
        );
        let hit = hits.get(drawer.selected);
        let raw = hit.and_then(|h| h.path.to_str()).unwrap_or(&drawer.query);
        let session = DeckSession::open(app.scope.resolve(raw)?)?;
        app.replace_session(session);
        if let Some(id) = hit.and_then(|h| h.slide_id) {
            app.select_slide(id)
        }
    } else {
        // The frame has no filesystem scope. Only pass presentation labels to
        // the painter, and resolve the selected hit again when opening.
        drawer.file_hits = hits.iter().map(|hit| label(hit, app.ui.ko)).collect();
    }
    Ok(())
}

pub(super) fn populate_files(app: &mut StudioApp) {
    if app
        .right_drawer
        .as_ref()
        .is_some_and(|d| d.kind == DrawerKind::Files)
    {
        list_dir(app);
        if let Err(e) = quick_open(app, KeyCode::Null) {
            app.toasts.error(e.to_string())
        }
    }
}

/// `path` passes the session's `--root` check (always true without a root).
fn within(app: &StudioApp, path: &Path) -> bool {
    path.to_str().is_some_and(|s| app.scope.resolve(s).is_ok())
}

/// The browsed folder: the last one, else the deck's, the `--root` or the cwd.
fn files_root(app: &StudioApp) -> PathBuf {
    let deck_dir = app
        .session
        .path()
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())
        .and_then(|p| std::path::absolute(p).ok())
        .filter(|p| within(app, p));
    let scope_root = app.scope.resolve(".").ok().filter(|p| p.is_absolute());
    app.ui
        .files_dir
        .clone()
        .filter(|p| within(app, p))
        .or(deck_dir)
        .or(scope_root)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default()
}

fn outside(ko: bool) -> &'static str {
    if ko {
        "--root 밖의 폴더는 열 수 없습니다"
    } else {
        "path outside --root"
    }
}

/// Fill `ui.files_entries`: `..` first when the parent stays inside `--root`,
/// then folders, then `.pptx`/`.pptm` decks, each sorted by name.
fn list_dir(app: &mut StudioApp) {
    let dir = files_root(app);
    let mut entries: Vec<(String, bool)> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            let is_dir = path.is_dir();
            let deck = path
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| x.eq_ignore_ascii_case("pptx") || x.eq_ignore_ascii_case("pptm"));
            (!name.starts_with(['.', '~']) && (is_dir || deck)).then_some((name, is_dir))
        })
        .collect();
    entries.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
    });
    if dir.parent().is_some_and(|p| within(app, p)) {
        entries.insert(0, ("..".into(), true))
    }
    app.ui.files_dir = Some(dir);
    app.ui.files_entries = entries;
}

fn browse_up(app: &mut StudioApp) -> Result<()> {
    let dir = files_root(app);
    let parent = dir
        .parent()
        .filter(|p| within(app, p))
        .context(outside(app.ui.ko))?;
    app.ui.files_dir = Some(parent.to_path_buf());
    list_dir(app);
    Ok(())
}

fn open_path(app: &mut StudioApp, path: &Path) -> Result<()> {
    ensure!(
        !app.dirty,
        "{}",
        if app.ui.ko {
            "열기 전에 변경 내용을 저장하세요"
        } else {
            "Save changes before opening a deck"
        }
    );
    let raw = path.to_str().context("path is not valid UTF-8")?;
    let session = DeckSession::open(app.scope.resolve(raw)?)?;
    app.replace_session(session);
    Ok(())
}

fn open_entry(app: &mut StudioApp, i: usize) -> Result<()> {
    let (name, is_dir) = app
        .ui
        .files_entries
        .get(i)
        .cloned()
        .context("No such file")?;
    if name == ".." {
        return browse_up(app);
    }
    let path = files_root(app).join(name);
    if !is_dir {
        return open_path(app, &path);
    }
    ensure!(within(app, &path), "{}", outside(app.ui.ko));
    app.ui.files_dir = Some(path);
    list_dir(app);
    Ok(())
}

/// Built-in themes offered as starting points next to the blank deck.
pub const TEMPLATES: [usize; 3] = [1, 2, 3];

fn open_template(app: &mut StudioApp, theme: usize) -> Result<()> {
    ensure!(!app.read_only, "writes disabled by --read-only");
    ensure!(
        !app.dirty,
        "{}",
        if app.ui.ko {
            "새로 만들기 전에 변경 내용을 저장하세요"
        } else {
            "Save changes before starting a new deck"
        }
    );
    app.replace_session(DeckSession::blank()?);
    let master_part = app
        .active_layout()
        .context("Missing slide master")?
        .master_part
        .clone();
    app.apply_deck_edits(
        &[PptxEdit::ApplyTheme {
            master_part,
            theme_xml: builtin_themes()[theme].1.into(),
        }],
        None,
    )
}

/// The indexed folder and database, and the run's outcome.
type IndexJob = (
    PathBuf,
    PathBuf,
    mpsc::Receiver<std::result::Result<IndexStats, String>>,
);
thread_local! {static INDEXER: RefCell<Option<IndexJob>> = const { RefCell::new(None) };}

/// Index the browsed folder on a worker thread. A read-only session never
/// opens the index for writing, so it never creates `index.db`.
pub fn start_indexing(app: &mut StudioApp) {
    if app.read_only {
        app.toasts.info(if app.ui.ko {
            "읽기 전용: 색인 사용 안 함"
        } else {
            "Indexing disabled (read-only)"
        });
        return;
    }
    if app.ui.files_indexing {
        return;
    }
    let root = files_root(app);
    let db = index::default_db_path();
    let (tx, rx) = mpsc::channel();
    let job = (root.clone(), db.clone(), rx);
    std::thread::spawn(move || {
        let result = index::open_index_rw(&db)
            .and_then(|mut conn| index::index_root(&mut conn, &root))
            .map_err(|e| e.to_string());
        let _ = tx.send(result);
    });
    INDEXER.set(Some(job));
    app.ui.files_indexing = true;
}

/// Take a finished index run, if any, and refresh the Files drawer.
/// Returns true when something changed and the frame needs a repaint.
pub fn poll_index_result(app: &mut StudioApp) -> bool {
    let result = INDEXER.with_borrow(|job| match job.as_ref()?.2.try_recv() {
        Ok(result) => Some(result),
        Err(mpsc::TryRecvError::Empty) => None,
        Err(mpsc::TryRecvError::Disconnected) => Some(Err("indexer stopped".into())),
    });
    let Some(result) = result else {
        return false;
    };
    let Some((root, db, _)) = INDEXER.take() else {
        return false;
    };
    app.ui.files_indexing = false;
    // A run for a folder or database the drawer no longer shows says nothing about it.
    if !files_root(app).starts_with(&root) || db != index::default_db_path() {
        return true;
    }
    match result {
        Ok(s) => app.toasts.success(if app.ui.ko {
            format!("색인 완료: 추가 {} · 갱신 {}", s.added, s.updated)
        } else {
            format!("Indexed: {} added · {} updated", s.added, s.updated)
        }),
        Err(e) => app.toasts.error(e),
    }
    populate_files(app);
    true
}

fn modern(c: &CommentEntry) -> bool {
    c.format == CommentFormat::Modern365
}

/// `ui.editing_comment_id` while the author name, not a comment, is edited.
const AUTHOR_EDIT: &str = "\u{1}author";

/// Who new comments and replies are from: the chosen name, else the OS user.
pub fn comment_author(ui: &StudioUiState) -> String {
    [ui.comment_author.clone()]
        .into_iter()
        .chain(["USERNAME", "USER"].map(|k| std::env::var(k).unwrap_or_default()))
        .map(|s| s.trim().to_owned())
        .find(|s| !s.is_empty())
        .unwrap_or_else(|| "Author".into())
}

/// One listed comment thread and the slide it sits on.
pub struct CommentRow {
    pub slide_id: u32,
    pub slide_index: usize,
    pub comment: CommentEntry,
}

/// [comment_rows] for the frame, parsed once per document revision and filter.
fn view_comment_rows(view: &StudioFrameView<'_>) -> Result<Rc<Vec<CommentRow>>> {
    type Key = (u64, u64, u64, usize, bool, bool);
    thread_local! {static ROWS: RefCell<Option<(Key, Rc<Vec<CommentRow>>)>> = const { RefCell::new(None) };}
    let key = (
        view.session_id,
        view.deck_epoch,
        view.deck.package().revision(),
        view.active_slide_index,
        view.ui.comment_deck_wide,
        view.ui.comment_filter_unresolved,
    );
    ROWS.with_borrow_mut(|cache| {
        if let Some((_, rows)) = cache.as_ref().filter(|(k, _)| *k == key) {
            return Ok(rows.clone());
        }
        let rows = Rc::new(comment_rows(view.deck, view.ui, view.active_slide_index)?);
        *cache = Some((key, rows.clone()));
        Ok(rows)
    })
}

/// The Review drawer's threads, in slide order: the current slide or the
/// whole deck, without resolved ones under the filter. Row `i` is `ModalItem(i)`.
pub fn comment_rows(deck: &PptxDeck, ui: &StudioUiState, active: usize) -> Result<Vec<CommentRow>> {
    let mut rows = vec![];
    for slide in deck
        .slides()
        .iter()
        .filter(|s| ui.comment_deck_wide || s.index == active)
    {
        for comment in deck.comments(slide.slide_id)? {
            if !(ui.comment_filter_unresolved && comment.resolved == Some(true)) {
                rows.push(CommentRow {
                    slide_id: slide.slide_id,
                    slide_index: slide.index,
                    comment,
                })
            }
        }
    }
    Ok(rows)
}

/// Pick comment row `i` for the next key.
pub(super) fn pick_row(app: &mut StudioApp, i: usize) {
    let rows = comment_rows(app.session.deck(), &app.ui, app.current_slide_index());
    let id = (rows.ok()).and_then(|rows| Some(rows.get(i)?.comment.id.clone()));
    if let Some(d) = app.right_drawer.as_mut() {
        d.selected = i;
        d.row_selected = id.is_some();
        d.row_comment = id;
    }
}

/// The comment being edited, unless it is the author name.
fn edited_comment(ui: &StudioUiState) -> Option<&str> {
    (ui.editing_comment_id.as_deref()).filter(|id| *id != AUTHOR_EDIT)
}

/// The edited comment left the list and no other row was picked, so `selected` is only an old
/// position that no command may use.
fn edit_orphaned(app: &StudioApp, rows: &[CommentRow]) -> bool {
    !app.right_drawer.as_ref().is_some_and(|d| d.row_selected)
        && edited_comment(&app.ui).is_some_and(|id| rows.iter().all(|r| r.comment.id != id))
}

/// Keys return from the canvas to the drawer: pick the comment being edited again.
pub(super) fn refocus(app: &mut StudioApp) {
    let review = |d: &RightDrawerState| d.kind == DrawerKind::Review && !d.row_selected;
    let (true, Some(id)) = (
        app.right_drawer.as_ref().is_some_and(review),
        edited_comment(&app.ui),
    ) else {
        return;
    };
    let rows = comment_rows(app.session.deck(), &app.ui, app.current_slide_index());
    if let Some(i) = (rows.ok()).and_then(|rows| rows.iter().position(|r| r.comment.id == id)) {
        pick_row(app, i);
    }
}

/// Follow a picked comment to its row in the changed deck, and drop a comment or animation row
/// that the deck or slide no longer shows.
pub(super) fn recheck_row(app: &mut StudioApp, slide_changed: bool) {
    let Some(d) = app.right_drawer.as_ref().filter(|d| d.row_selected) else {
        return;
    };
    let deck = app.session.deck();
    let mut selected = d.selected;
    let keep = match d.kind {
        DrawerKind::Review if slide_changed && !app.ui.comment_deck_wide => false,
        DrawerKind::Review => {
            let rows = comment_rows(deck, &app.ui, app.current_slide_index()).unwrap_or_default();
            // Slides can hold comments with equal IDs, so the nearest row wins.
            let row = (0..rows.len())
                .filter(|&i| d.row_comment.as_ref() == Some(&rows[i].comment.id))
                .min_by_key(|i| i.abs_diff(d.selected));
            selected = row.unwrap_or(selected);
            row.is_some()
        }
        DrawerKind::Animations => {
            let list = deck.slide_animations(app.ui.selected_slide_id);
            !slide_changed && app.ui.anim_selected < list.map_or(0, |l| l.len())
        }
        _ => true,
    };
    if let Some(d) = app.right_drawer.as_mut() {
        d.selected = selected;
        d.row_selected = keep;
        d.row_comment = d.row_comment.take().filter(|_| keep);
    }
}

fn finish_edit(app: &mut StudioApp) {
    app.ui.editing_comment_id = None;
    if let Some(d) = app.right_drawer.as_mut() {
        d.query.clear()
    }
    app.editor = Editor::new(app.ui.ime_hangul);
}

fn begin_edit(app: &mut StudioApp, id: String, text: String) {
    app.ui.editing_comment_id = Some(id);
    app.editor = Editor::new(app.ui.ime_hangul);
    app.editor.caret = text.len();
    if let Some(d) = app.right_drawer.as_mut() {
        d.query = text
    }
}

fn edit_comment(app: &mut StudioApp, i: usize) -> Result<()> {
    ensure!(!app.read_only, "writes disabled by --read-only");
    let rows = comment_rows(app.session.deck(), &app.ui, app.current_slide_index())?;
    let c = &rows.get(i).context("Select a comment")?.comment;
    let (id, text) = (c.id.clone(), c.text.clone());
    begin_edit(app, id, text);
    pick_row(app, i);
    Ok(())
}

/// Show comment `i`: its slide, and the shape it is anchored to.
fn jump_to_comment(app: &mut StudioApp, i: usize) {
    let Ok(rows) = comment_rows(app.session.deck(), &app.ui, app.current_slide_index()) else {
        return;
    };
    let Some(row) = rows.get(i) else { return };
    if app.current_slide_id() != Some(row.slide_id) {
        app.select_slide(row.slide_id)
    }
    if let CommentAnchor::Shape(id) | CommentAnchor::TextRange { shape_id: id, .. } =
        row.comment.anchor
    {
        canvas_edit::select(app, [id])
    }
    pick_row(app, i);
}

/// Clicks on the drawer's own controls; `None` leaves the rest to the list.
fn drawer_click(app: &mut StudioApp, kind: DrawerKind, hit: StudioHit) -> Option<InputOutcome> {
    let reset = |app: &mut StudioApp| {
        if let Some(d) = app.right_drawer.as_mut() {
            d.selected = 0;
            d.scroll = 0;
            d.row_selected = false;
        }
    };
    let result = match (kind, hit) {
        (DrawerKind::Review, StudioHit::CommentAuthorEdit) => {
            let name = comment_author(&app.ui);
            begin_edit(app, AUTHOR_EDIT.into(), name);
            Ok(())
        }
        (DrawerKind::Review, StudioHit::CommentEdit(i)) => edit_comment(app, i),
        (DrawerKind::Review, StudioHit::CommentScopeToggle) => {
            app.ui.comment_deck_wide ^= true;
            reset(app);
            Ok(())
        }
        (DrawerKind::Review, StudioHit::CommentFilterToggle) => {
            app.ui.comment_filter_unresolved ^= true;
            reset(app);
            Ok(())
        }
        (DrawerKind::Files, StudioHit::FileBrowserUp) => browse_up(app),
        (DrawerKind::Files, StudioHit::FileBrowserEntry(i)) => open_entry(app, i),
        (DrawerKind::Files, StudioHit::FileRecent(i)) => match app.recent.paths.get(i).cloned() {
            Some(path) => open_path(app, &path),
            None => Ok(()),
        },
        (DrawerKind::Files, StudioHit::ModalItem(INDEX)) => {
            start_indexing(app);
            Ok(())
        }
        (DrawerKind::Files, StudioHit::ModalItem(i))
            if (TEMPLATE..TEMPLATE + TEMPLATES.len()).contains(&i) =>
        {
            open_template(app, TEMPLATES[i - TEMPLATE])
        }
        _ => return None,
    };
    if let Err(e) = result {
        app.toasts.error(e.to_string())
    }
    Some(InputOutcome::Base)
}

fn review(app: &mut StudioApp, key: KeyEvent) -> Result<()> {
    use KeyCode::*;
    let ko = app.ui.ko;
    let slide_id = app.current_slide_id().context(if ko {
        "슬라이드를 선택하세요"
    } else {
        "Select a slide"
    })?;
    let active = app.current_slide_index();
    let comments = comment_rows(app.session.deck(), &app.ui, active)?;
    let drawer = app.right_drawer.as_mut().unwrap();
    navigate(&mut drawer.selected, comments.len(), key.code);
    if matches!(key.code, Up | Down) {
        let selected = drawer.selected;
        pick_row(app, selected);
        return Ok(());
    }
    let orphaned = edit_orphaned(app, &comments);
    let drawer = app.right_drawer.as_mut().unwrap();
    let text = drawer.query.trim().to_owned();
    let editing = app
        .ui
        .editing_comment_id
        .clone()
        .filter(|_| key.code == Enter && !key.modifiers.contains(KeyModifiers::CONTROL));
    if editing.as_deref() == Some(AUTHOR_EDIT) {
        app.ui.comment_author = text;
        finish_edit(app);
        return Ok(());
    }
    ensure!(
        !app.read_only,
        "{}",
        if ko {
            "읽기 전용입니다"
        } else {
            "writes disabled by --read-only"
        }
    );
    let missing = if ko {
        "댓글을 찾을 수 없습니다"
    } else {
        "Comment not found"
    };
    let plain_enter = key.code == Enter && !key.modifiers.contains(KeyModifiers::CONTROL);
    ensure!(!orphaned || plain_enter, "{missing}");
    let current = || {
        comments.get(drawer.selected).context(if ko {
            "댓글을 선택하세요"
        } else {
            "Select a comment"
        })
    };
    let thread = || {
        current().and_then(|c| {
            Some(c).filter(|c| modern(&c.comment)).context(if ko {
                "최신 형식의 댓글을 선택하세요"
            } else {
                "Select a modern thread"
            })
        })
    };
    let author = comment_author(&app.ui);
    let edit = match key.code {
        _ if editing.is_some() && text.is_empty() => return Ok(()),
        _ if editing.is_some() => {
            let id = editing.unwrap();
            let row = comments
                .iter()
                .find(|r| r.comment.id == id)
                .context(missing)?;
            PptxEdit::EditComment {
                slide_id: row.slide_id,
                id,
                text,
            }
        }
        Delete => {
            let row = current()?;
            PptxEdit::DeleteComment {
                slide_id: row.slide_id,
                id: row.comment.id.clone(),
            }
        }
        Enter if key.modifiers.contains(KeyModifiers::CONTROL) => {
            let row = thread()?;
            PptxEdit::ResolveComment {
                slide_id: row.slide_id,
                id: row.comment.id.clone(),
                resolved: !row.comment.resolved.unwrap_or(false),
            }
        }
        _ if text.is_empty() => return Ok(()),
        Char('r' | 'R') => {
            let row = thread()?;
            PptxEdit::ReplyComment {
                slide_id: row.slide_id,
                id: row.comment.id.clone(),
                author,
                text,
            }
        }
        _ => PptxEdit::AddComment {
            slide_id,
            author,
            text,
            anchor: app
                .ui
                .selected_shape_id
                .map_or(CommentAnchor::Slide, CommentAnchor::Shape),
        },
    };
    let changed = app.apply_labeled_edits(std::slice::from_ref(&edit), None, None)?;
    if changed && matches!(edit, PptxEdit::AddComment { .. }) {
        let row = comments.iter().filter(|r| r.slide_index <= active).count();
        pick_row(app, row);
    }
    let drawer = app.right_drawer.as_mut().unwrap();
    if matches!(edit, PptxEdit::DeleteComment { .. }) {
        drawer.selected = drawer.selected.min(comments.len().saturating_sub(2))
    }
    if matches!(
        edit,
        PptxEdit::AddComment { .. } | PptxEdit::ReplyComment { .. } | PptxEdit::EditComment { .. }
    ) {
        finish_edit(app)
    }
    Ok(())
}

pub fn handle_event(app: &mut StudioApp, event: &Event) -> Option<InputOutcome> {
    use KeyCode::*;
    if app.ui.active_popover.is_none()
        && app
            .right_drawer
            .as_ref()
            .is_some_and(|d| matches!(d.kind, DrawerKind::Transitions | DrawerKind::Animations))
    {
        return super::theme_prefs::handle_drawer_event(app, event);
    }
    if app.ui.active_popover.is_some()
        || app.right_drawer.as_ref().is_some_and(|d| !handles(d.kind))
    {
        return None;
    }
    let click = match event {
        Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
            app.hits.hit(m.column, m.row)
        }
        _ => None,
    };
    let toggle = ActionId::ToggleFilesDrawer;
    let open_files = match &app.ui.edit_mode {
        EditMode::Normal => {
            click == Some(StudioHit::Action(toggle))
                || matches!(event,Event::Key(k) if !app.dirty && k.modifiers.contains(KeyModifiers::CONTROL) && matches!(k.code,Char('o'|'O')))
        }
        EditMode::Palette(state) => {
            click == Some(StudioHit::ModalItem(toggle as usize))
                || matches!(event,Event::Key(k) if k.code==Enter && state.selected_entry_index()==Some(toggle as usize))
        }
        _ => return None,
    };
    if open_files {
        app.perform_action(toggle);
        return Some(InputOutcome::Base);
    }
    if !matches!(app.ui.edit_mode, EditMode::Normal) {
        return None;
    }
    let kind = app.right_drawer.as_ref()?.kind;
    if matches!(event,Event::Key(k) if k.code==Esc) && app.ui.editing_comment_id.is_some() {
        let rows = comment_rows(app.session.deck(), &app.ui, app.current_slide_index());
        let orphaned = edit_orphaned(app, &rows.unwrap_or_default());
        finish_edit(app);
        if orphaned {
            // The next Delete must not reach another comment or an earlier selected shape.
            app.leave_drawer();
            canvas_edit::select(app, []);
        }
        return Some(InputOutcome::Base);
    }
    if matches!(event,Event::Key(k) if k.code==Esc) {
        app.close_drawer();
        app.editor = Editor::new(app.ui.ime_hangul);
        return Some(InputOutcome::Base);
    }
    let area = app
        .layout
        .right_drawer_overlay
        .unwrap_or(app.layout.right_drawer);
    if let Event::Mouse(m) = event {
        if !area.contains((m.column, m.row).into()) {
            return None;
        }
        match m.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let down = m.kind == MouseEventKind::ScrollDown;
                let drawer = app.right_drawer.as_mut()?;
                drawer.scroll = if down {
                    drawer.scroll + 1
                } else {
                    drawer.scroll.saturating_sub(1)
                };
                if kind == DrawerKind::Files
                    && down
                    && drawer.scroll + usize::from(area.height) >= drawer.file_hits.len()
                {
                    populate_files(app)
                }
                scroll_to_selection(app, area, true);
                return Some(InputOutcome::Base);
            }
            MouseEventKind::Down(MouseButton::Left)
                if app.hits.hit(m.column, m.row) == Some(StudioHit::ModalInput) =>
            {
                let field = app.hits.find_rect(|h| *h == StudioHit::ModalInput)?;
                app.editor.click(
                    &app.right_drawer.as_ref()?.query,
                    field,
                    m.column,
                    m.row,
                    false,
                );
                return Some(InputOutcome::Base);
            }
            _ => {}
        }
    }
    if let Some(outcome) = click.and_then(|hit| drawer_click(app, kind, hit)) {
        return Some(outcome);
    }
    if kind == DrawerKind::Audit {
        let result = audit_drawer::handle_event(app, event)?;
        scroll_to_selection(app, area, false);
        return Some(result);
    }
    let click = clicked(app, event);
    let drawer = app.right_drawer.as_mut()?;
    let files = kind == DrawerKind::Files;
    let key = match event {
        _ if click.is_some_and(|i| i >= ADD) => match click? {
            ADD => KeyEvent::new(Enter, KeyModifiers::NONE),
            REPLY => KeyEvent::new(Char('r'), KeyModifiers::CONTROL),
            RESOLVE => KeyEvent::new(Enter, KeyModifiers::CONTROL),
            DELETE => KeyEvent::new(Delete, KeyModifiers::CONTROL),
            _ => return None,
        },
        _ if click.is_some() => {
            drawer.selected = click?;
            if !files {
                jump_to_comment(app, click?);
                return Some(InputOutcome::Base);
            }
            KeyEvent::new(Enter, KeyModifiers::NONE)
        }
        Event::Key(k)
            if matches!(k.code, Up | Down | Enter)
                || (!files
                    && (matches!(k.code, Delete | Char('r' | 'R'))
                        && k.modifiers.contains(KeyModifiers::CONTROL))) =>
        {
            *k
        }
        Event::Key(k)
            if !k
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                && matches!(
                    k.code,
                    Char(_) | Backspace | Delete | Left | Right | Home | End
                ) =>
        {
            app.editor.edit(&mut drawer.query, *k, true);
            KeyEvent::new(Null, KeyModifiers::NONE)
        }
        Event::Paste(text) => {
            app.editor.paste(&mut drawer.query, text, false);
            super::clipboard::text_pasted(text, false);
            KeyEvent::new(Null, KeyModifiers::NONE)
        }
        _ => return None,
    };
    let result = if files {
        if key.code == Null {
            drawer.scroll = 0;
            drawer.selected = 0
        }
        quick_open(app, key.code)
    } else if key.code != Null {
        review(app, key)
    } else {
        Ok(())
    };
    if let Err(e) = result {
        app.toasts.error(e.to_string())
    }
    if key.code != Null || files {
        scroll_to_selection(app, area, false)
    }
    Some(InputOutcome::Base)
}

fn handles(kind: DrawerKind) -> bool {
    matches!(
        kind,
        DrawerKind::Files | DrawerKind::Review | DrawerKind::Audit
    )
}

pub fn action(kind: DrawerKind) -> ActionId {
    match kind {
        DrawerKind::Files => ActionId::ToggleFilesDrawer,
        DrawerKind::Review => ActionId::ToggleReviewDrawer,
        DrawerKind::Audit => ActionId::ToggleAuditDrawer,
        DrawerKind::Format => ActionId::ToggleFormatDrawer,
        DrawerKind::Selection => ActionId::ToggleSelectionPane,
        DrawerKind::Transitions => ActionId::ToggleTransitionsDrawer,
        DrawerKind::Animations => ActionId::ToggleAnimationsDrawer,
    }
}

const DELETE: usize = usize::MAX;
const RESOLVE: usize = DELETE - 1;
const REPLY: usize = DELETE - 2;
const ADD: usize = DELETE - 3;
/// Files drawer: the index button and the template tiles.
const INDEX: usize = DELETE - 4;
const TEMPLATE: usize = DELETE - 8;

// Both surfaces use the same wrapped rows, selection and hit coordinates.
struct List {
    summary: String,
    rows: Vec<(usize, String)>,
    reopen: bool,
}
fn list(view: &StudioFrameView<'_>, width: u16) -> List {
    let d = view.right_drawer.unwrap();
    let ko = view.ui.ko;
    let width = usize::from(width.max(1));
    let mut reopen = false;
    let (summary, rows) = match d.kind {
        DrawerKind::Files => {
            let summary = match (ko, d.file_hits.is_empty()) {
                (true, true) => "경로 입력 또는 pptx index . 실행",
                (false, true) => "Type a path or run pptx index .",
                (true, false) => "↑↓ 선택 · Enter 열기",
                _ => "↑↓ Select · Enter Open",
            };
            (
                summary.into(),
                d.file_hits.iter().cloned().enumerate().collect(),
            )
        }
        DrawerKind::Audit => audit_drawer::findings(view, width),
        DrawerKind::Review => {
            let mut rows = vec![];
            let comments = match view_comment_rows(view) {
                Ok(c) => c,
                Err(e) => {
                    return List {
                        summary: e.to_string(),
                        rows,
                        reopen,
                    }
                }
            };
            let selected = d.selected.min(comments.len().saturating_sub(1));
            for (i, row) in comments.iter().enumerate() {
                let c = &row.comment;
                let resolved = c.resolved == Some(true);
                if i == selected {
                    reopen = resolved
                }
                let state = if resolved { "✓ " } else { "" };
                let slide = if view.ui.comment_deck_wide {
                    format!("S{} · ", row.slide_index + 1)
                } else {
                    String::new()
                };
                rows.push((i, format!("{slide}{state}{}", c.author)));
                for item in std::iter::once(c).chain(&c.replies) {
                    let text = if item.id == c.id {
                        item.text.clone()
                    } else {
                        format!("↳ {} · {}", item.author, item.text)
                    };
                    rows.extend(
                        wrap_plain_text(&text, width)
                            .into_iter()
                            .map(|line| (i, line)),
                    );
                }
            }
            (String::new(), rows)
        }
        _ => unreachable!(),
    };
    List {
        summary,
        rows,
        reopen,
    }
}

/// Rows of the Files drawer's folder browser, shown while the query is empty:
/// index bar, folder, entries, recent files and the new-deck row.
fn browser_rows(view: &StudioFrameView<'_>, height: u16) -> u16 {
    if !view.right_drawer.is_some_and(|d| d.query.is_empty()) {
        return 0;
    }
    let recent = recent_rows(view);
    let fixed = 3 + recent;
    let budget = height.saturating_sub(5) / 2;
    let entries = (view.ui.files_entries.len() as u16).min(budget.saturating_sub(fixed).max(2));
    (fixed + entries).min(height.saturating_sub(6))
}

fn recent_rows(view: &StudioFrameView<'_>) -> u16 {
    match view.recent_files.len().min(3) as u16 {
        0 => 0,
        n => n + 1,
    }
}

/// Rows above the scrolling list: header, field or tools, and the summary.
fn top_rows(view: &StudioFrameView<'_>, height: u16) -> u16 {
    match view.right_drawer.map(|d| d.kind) {
        Some(DrawerKind::Audit) => 2,
        Some(DrawerKind::Review) => 6,
        _ => 5 + browser_rows(view, height),
    }
}

fn scroll_to_selection(app: &mut StudioApp, area: Rect, wheel: bool) {
    if !app.right_drawer.as_ref().is_some_and(|d| handles(d.kind)) {
        return;
    }
    let view = app.frame_view();
    let list = list(&view, area.width.saturating_sub(2));
    let height = usize::from(
        area.height
            .saturating_sub(top_rows(&view, area.height))
            .max(1),
    );
    let d = app.right_drawer.as_mut().unwrap();
    d.scroll = d.scroll.min(list.rows.len().saturating_sub(height));
    if wheel {
        let visible = &list.rows[d.scroll..list.rows.len().min(d.scroll + height)];
        if let (Some(first), Some(last)) = (visible.first(), visible.last()) {
            let row = d.selected.clamp(first.0, last.0);
            let moved = row != d.selected;
            d.selected = row;
            if moved && d.kind == DrawerKind::Review && app.drawer_focus {
                pick_row(app, row);
            }
        }
    } else if let Some(start) = list.rows.iter().position(|(i, _)| *i == d.selected) {
        let end = list.rows.partition_point(|(i, _)| *i <= d.selected);
        d.scroll = d.scroll.max(end.saturating_sub(height)).min(start);
    }
}

fn controls(
    mut area: Rect,
    view: &StudioFrameView<'_>,
    reopen: bool,
) -> [(Rect, StudioHit, &'static str); 4] {
    let save = view.ui.editing_comment_id.is_some();
    let labels = if view.ui.ko {
        [
            if save { "저장" } else { "추가" },
            "답글",
            if reopen { "다시 열기" } else { "해결" },
            "삭제",
        ]
    } else {
        [
            if save { "Save" } else { "Add" },
            "Reply",
            if reopen { "Reopen" } else { "Resolve" },
            "Delete",
        ]
    };
    let ids = [ADD, REPLY, RESOLVE, DELETE];
    std::array::from_fn(|i| {
        let w = area.width / (4 - i as u16);
        (
            columns(&mut area, w),
            StudioHit::ModalItem(ids[i]),
            labels[i],
        )
    })
}

fn field_text(view: &StudioFrameView<'_>, width: u16) -> String {
    let drawer = view.right_drawer.unwrap();
    if drawer.query.is_empty() {
        let editing = view.ui.editing_comment_id.as_deref();
        return match (view.ui.ko, drawer.kind == DrawerKind::Files) {
            (true, true) => "▏파일 검색…",
            (false, true) => "▏Search files…",
            (true, false) if editing == Some(AUTHOR_EDIT) => "▏이름 입력…",
            (false, false) if editing == Some(AUTHOR_EDIT) => "▏Your name…",
            (true, false) if editing.is_some() => "▏댓글 수정…",
            (false, false) if editing.is_some() => "▏Edit comment…",
            (true, false) => "▏댓글 입력…",
            _ => "▏Add comment…",
        }
        .into();
    }
    let caret = drawer.query.floor_char_boundary(view.editor.caret);
    let start = view
        .editor
        .scroll_start(&drawer.query, width.saturating_sub(1))
        .min(caret);
    inline(&format!(
        "{}▏{}",
        &drawer.query[start..caret],
        &drawer.query[caret..]
    ))
    .into_owned()
}

pub fn paint(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
    area: Rect,
) {
    let Some(d) = view.right_drawer.filter(|d| handles(d.kind)) else {
        return;
    };
    let p = view.palette;
    let full = area;
    ctx.surf.clear(p.chrome_drawer);
    let mut inactive = HitMap::new();
    let hits = if matches!(view.ui.edit_mode, EditMode::Normal) {
        hits
    } else {
        &mut inactive
    };
    let mut bar = Chrome::new(view, area, ctx, hits);
    bar.register(area, StudioHit::ModalCard);
    bar.register(
        Rect { height: 1, ..area },
        StudioHit::Action(action(d.kind)),
    );
    let mut area = area.inner(Margin::new(1, 0));
    let toggle = action(d.kind);
    bar.button(
        rows(&mut area, 1),
        StudioHit::Action(toggle),
        toggle.label(view.ui.ko),
        false,
    );
    let list = list(view, area.width);
    if d.kind == DrawerKind::Review {
        review_tools(view, &mut bar, rows(&mut area, 1));
    }
    if d.kind != DrawerKind::Audit {
        let field = rows(&mut area, 3);
        let [x, y, w, h] = bar.px(field);
        bar.ctx.surf.fill_rounded_rect([x, y, w, h], 5., p.accent);
        bar.ctx
            .surf
            .fill_rounded_rect([x + 1., y + 1., w - 2., h - 2.], 4., p.chrome_bg);
        let inner = field.inner(Margin::new(1, 1));
        bar.register(inner, StudioHit::ModalInput);
        bar.label(
            inner,
            &field_text(view, inner.width),
            p.ink,
            UiFontRole::Primary,
        );
    }
    if d.kind == DrawerKind::Files {
        let height = browser_rows(view, full.height);
        if height > 0 {
            paint_browser(view, &mut bar, rows(&mut area, height));
        }
    }
    let row = rows(&mut area, 1);
    if d.kind == DrawerKind::Review {
        for (r, hit, label) in controls(row, view, list.reopen) {
            bar.button(r, hit, label, hit == StudioHit::ModalItem(ADD))
        }
    } else {
        bar.label(row, &list.summary, p.ink, UiFontRole::Secondary)
    }
    let mut previous = None;
    let rows_with_heading: Vec<_> = list
        .rows
        .into_iter()
        .map(|(i, text)| {
            let heading = previous != Some(i);
            previous = Some(i);
            (i, text, heading)
        })
        .collect();
    for (row, (i, text, heading)) in area
        .rows()
        .zip(rows_with_heading.into_iter().skip(d.scroll))
    {
        bar.register(row, StudioHit::ModalItem(i));
        if i == d.selected {
            bar.ctx.surf.fill_rect(bar.px(row), p.accent_soft)
        }
        let mut label = row;
        let mut text = text.as_str();
        if heading && d.kind == DrawerKind::Review && !view.read_only {
            let edit = if view.ui.ko { "수정" } else { "Edit" };
            let w = (bar.width(edit, UiFontRole::Secondary) + 2).min(label.width);
            bar.button(
                trailing(&mut label, w),
                StudioHit::CommentEdit(i),
                edit,
                false,
            );
        }
        let audit = (d.kind == DrawerKind::Audit)
            .then(|| {
                (text.strip_prefix("[!] ").map(|rest| (true, rest)))
                    .or_else(|| text.strip_prefix("[i] ").map(|rest| (false, rest)))
            })
            .flatten();
        if let Some((warn, rest)) = audit {
            let w = label.width.min(6);
            let badge = columns(&mut label, w);
            bar.pill(badge, if warn { p.badge_amber } else { SLATE });
            bar.center(
                badge,
                if warn { "WARN" } else { "INFO" },
                [255; 4],
                UiFontRole::Secondary,
            );
            if let Some(fix) = audit_drawer::quick_fix(view, i) {
                let fix_label = fix.label(view.ui.ko);
                let w = (bar.width(fix_label, UiFontRole::Secondary) + 2).min(label.width);
                bar.button(
                    trailing(&mut label, w),
                    StudioHit::AuditQuickFix(i),
                    fix_label,
                    false,
                );
            }
            text = rest;
        }
        bar.label(
            label,
            &inline(text),
            if i == d.selected { p.accent } else { p.ink },
            UiFontRole::Secondary,
        );
    }
    let drag = view.ui.drawer_drag.is_some();
    if drag || view.ui.hover == Some(StudioHit::RightDrawerDivider) {
        let [x, y, _, h] = bar.px(Rect { width: 1, ..full });
        bar.ctx
            .surf
            .fill_rect([x, y, if drag { 3. } else { 2. }, h], p.accent);
    }
}

/// INFO badges: a neutral slate that reads on both themes.
const SLATE: [u8; 4] = [100, 116, 139, 255];

fn review_tools(view: &StudioFrameView<'_>, bar: &mut Chrome<'_, '_>, mut row: Rect) {
    let ko = view.ui.ko;
    let ui = view.ui;
    let scope = match (ui.comment_deck_wide, ko) {
        (true, true) => "모든 슬라이드",
        (true, false) => "All slides",
        (false, true) => "현재 슬라이드",
        (false, false) => "This slide",
    };
    let filter = match (ui.comment_filter_unresolved, ko) {
        (true, true) => "미해결",
        (true, false) => "Open",
        (false, true) => "전체",
        (false, false) => "All",
    };
    let fw = (bar.width(filter, UiFontRole::Secondary) + 2).min(row.width);
    let filter_rect = trailing(&mut row, fw);
    let sw = (bar.width(scope, UiFontRole::Secondary) + 2).min(row.width);
    let scope_rect = trailing(&mut row, sw);
    bar.button(
        row,
        StudioHit::CommentAuthorEdit,
        &inline(&comment_author(ui)),
        ui.editing_comment_id.as_deref() == Some(AUTHOR_EDIT),
    );
    bar.button(
        scope_rect,
        StudioHit::CommentScopeToggle,
        scope,
        ui.comment_deck_wide,
    );
    bar.button(
        filter_rect,
        StudioHit::CommentFilterToggle,
        filter,
        ui.comment_filter_unresolved,
    );
}

fn display_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned()
}

/// The end of `s`, which names the folder, within `width` characters.
fn tail(s: &str, width: usize) -> String {
    let count = s.chars().count();
    if count <= width {
        return s.into();
    }
    let skip = count + 1 - width.max(1);
    std::iter::once('…').chain(s.chars().skip(skip)).collect()
}

fn paint_browser(view: &StudioFrameView<'_>, bar: &mut Chrome<'_, '_>, mut area: Rect) {
    use UiFontRole::Secondary;
    let p = view.palette;
    let ko = view.ui.ko;
    let t = |en: &'static str, kr: &'static str| if ko { kr } else { en };
    let row = rows(&mut area, 1);
    if view.read_only {
        bar.label(
            row,
            t(
                "Indexing disabled (read-only)",
                "읽기 전용: 색인 사용 안 함",
            ),
            p.muted,
            Secondary,
        );
    } else if view.ui.files_indexing {
        bar.label(row, t("Indexing…", "색인 중…"), p.accent, Secondary);
    } else {
        let label = t("F5 Index folder", "F5 폴더 색인");
        let w = (bar.width(label, Secondary) + 2).min(row.width);
        bar.button(
            Rect { width: w, ..row },
            StudioHit::ModalItem(INDEX),
            label,
            false,
        );
    }
    let row = rows(&mut area, 1);
    let dir = view
        .ui
        .files_dir
        .as_deref()
        .map(display_path)
        .unwrap_or_default();
    bar.label(
        row,
        &inline(&tail(&dir, usize::from(row.width))),
        p.ink_soft,
        Secondary,
    );
    let recent = recent_rows(view);
    let slots = usize::from(area.height.saturating_sub(recent + 1));
    let entries = &view.ui.files_entries;
    let more = entries.len() > slots;
    for (i, (name, is_dir)) in
        entries
            .iter()
            .enumerate()
            .take(if more { slots.saturating_sub(1) } else { slots })
    {
        let row = rows(&mut area, 1);
        let hit = if name == ".." {
            StudioHit::FileBrowserUp
        } else {
            StudioHit::FileBrowserEntry(i)
        };
        bar.register(row, hit);
        if bar.hover == Some(hit) {
            bar.ctx.surf.fill_rect(bar.px(row), p.btn_hover)
        }
        let (text, color) = if *is_dir {
            (format!("▸ {name}/"), p.ink_soft)
        } else {
            (format!("  {name}"), p.ink)
        };
        bar.label(row, &inline(&text), color, Secondary);
    }
    if more {
        let hidden = entries.len() + 1 - slots;
        let text = if ko {
            format!("… {hidden}개 더 · 입력해서 찾기")
        } else {
            format!("… {hidden} more · type to search")
        };
        bar.label(rows(&mut area, 1), &text, p.muted, Secondary);
    }
    if recent > 0 {
        bar.label(
            rows(&mut area, 1),
            t("Recent", "최근 파일"),
            p.muted,
            Secondary,
        );
        for (i, path) in view.recent_files.iter().take(3).enumerate() {
            let row = rows(&mut area, 1);
            let hit = StudioHit::FileRecent(i);
            bar.register(row, hit);
            if bar.hover == Some(hit) {
                bar.ctx.surf.fill_rect(bar.px(row), p.btn_hover)
            }
            let name = path
                .file_name()
                .map_or_else(|| display_path(path), |n| n.to_string_lossy().into_owned());
            bar.label(row, &inline(&format!("  {name}")), p.ink, Secondary);
        }
    }
    let mut row = Rect {
        y: area.bottom().saturating_sub(1),
        height: area.height.min(1),
        ..area
    };
    let new = t("+ New", "+ 새로 만들기");
    let w = (bar.width(new, Secondary) + 2).min(row.width);
    bar.button(
        columns(&mut row, w),
        StudioHit::Action(ActionId::NewDeck),
        new,
        true,
    );
    for (k, theme) in TEMPLATES.iter().enumerate() {
        let w = row.width / (TEMPLATES.len() - k) as u16;
        let r = columns(&mut row, w);
        let name = builtin_themes()[*theme].0;
        if view.read_only {
            bar.center(r, name, p.muted, Secondary)
        } else {
            bar.button(r, StudioHit::ModalItem(TEMPLATE + k), name, false)
        }
    }
}

/// Canvas markers for the current slide's comments, muted once resolved. Each
/// registers `CanvasCommentPin(i)`, `i` being the comment's index on the slide.
/// Paint after the canvas stage, on the canvas slot's surface.
pub fn paint_comment_pins(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    let area = view.layout.canvas;
    let Some(slide) = view.deck.slides().get(view.active_slide_index).cloned() else {
        return;
    };
    let comments = view.active_comments.map_or_else(
        || Cow::Owned(view.deck.comments(slide.slide_id).unwrap_or_default()),
        Cow::Borrowed,
    );
    if area.width < 2 || area.height == 0 || comments.is_empty() {
        return;
    }
    let shapes = canvas_edit::view_shapes(view, slide.slide_id);
    let (cw, ch) = (f32::from(view.cell_px.0), f32::from(view.cell_px.1));
    let [ox, oy, ..] = view.viewport.canvas_px;
    let pt = |emu: i64| emu as f32 / 12_700.;
    for (i, c) in comments.iter().enumerate() {
        let stacked = [6. + 18. * i as f32, 6.];
        let at = match c.anchor {
            CommentAnchor::Pos(x, y) if modern(c) => [pt(x), pt(y)],
            // Legacy positions count eighths of a point.
            CommentAnchor::Pos(x, y) => [x as f32 / 8., y as f32 / 8.],
            CommentAnchor::Shape(id) | CommentAnchor::TextRange { shape_id: id, .. } => {
                canvas_edit::find_shape(&shapes, id)
                    .and_then(|s| s.effective_xfrm.or(s.raw_xfrm))
                    .map_or(stacked, |x| [pt(x.off_x + x.ext_cx), pt(x.off_y)])
            }
            _ => stacked,
        };
        let [x, y] = view.viewport.pt_to_px(at);
        let col = ((x / cw).max(0.) as u16).clamp(area.x, area.right() - 2);
        let row = ((y / ch).max(0.) as u16).clamp(area.y, area.bottom() - 1);
        hits.push(Rect::new(col, row, 2, 1), StudioHit::CanvasCommentPin(i));
        let rect = [
            f32::from(col) * cw - ox,
            f32::from(row) * ch - oy,
            2. * cw,
            ch,
        ];
        let p = view.palette;
        let (fill, ink) = if c.resolved == Some(true) {
            (p.surface_elevated, p.muted)
        } else {
            (p.accent, [255; 4])
        };
        let hover = view.ui.hover == Some(StudioHit::CanvasCommentPin(i));
        ctx.surf.fill_rounded_rect(rect, ch * 0.45, fill);
        ctx.surf.stroke_rounded_rect(
            rect,
            ch * 0.45,
            if hover { 2. } else { 1. },
            if hover { p.accent } else { p.border },
        );
        let label = (i + 1).to_string();
        let size = ch * 0.6;
        let advance = ctx.measure_text(&label, size, Attrs::new());
        let pad = ((rect[2] - advance) * 0.5).max(0.);
        ctx.draw_text(
            &label,
            [rect[0] + pad, rect[1], rect[2] - pad, rect[3]],
            size,
            ink,
            Attrs::new(),
        );
    }
}

pub(super) fn render_text_drawer(
    frame: &mut Frame<'_>,
    area: Rect,
    view: &StudioFrameView<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    use super::text_ui::{buttons, paint_row};
    let d = view.right_drawer.unwrap();
    let s = &view.styles;
    let mut inactive = HitMap::new();
    let hits = if matches!(view.ui.edit_mode, EditMode::Normal) {
        hits
    } else {
        &mut inactive
    };
    hits.push(area, StudioHit::ModalCard);
    hits.push(
        Rect { height: 1, ..area },
        StudioHit::Action(action(d.kind)),
    );
    fill_surface(frame.buffer_mut(), area, s.sidebar_style());
    let mut area = area.inner(Margin::new(1, 0));
    let header = rows(&mut area, 1);
    let toggle = action(d.kind);
    paint_row(
        frame.buffer_mut(),
        header,
        toggle.label(view.ui.ko),
        s.title(true),
    );

    let list = list(view, area.width);
    if d.kind == DrawerKind::Review {
        let mut row = rows(&mut area, 1);
        let ui = view.ui;
        let tools = [
            (StudioHit::CommentAuthorEdit, comment_author(ui)),
            (
                StudioHit::CommentScopeToggle,
                if ui.comment_deck_wide {
                    "[All]"
                } else {
                    "[Slide]"
                }
                .into(),
            ),
            (
                StudioHit::CommentFilterToggle,
                if ui.comment_filter_unresolved {
                    "[Open]"
                } else {
                    "[All]"
                }
                .into(),
            ),
        ];
        for (k, (hit, label)) in tools.into_iter().enumerate() {
            let w = row.width / (3 - k as u16);
            let r = columns(&mut row, w);
            paint_row(frame.buffer_mut(), r, &inline(&label), s.keycap_style());
            hits.push(r, hit);
        }
    }
    if d.kind != DrawerKind::Audit {
        let field = rows(&mut area, 3);
        frame.render_widget(Block::bordered().border_style(s.accent_bold_style()), field);
        let inner = field.inner(Margin::new(1, 1));
        hits.push(inner, StudioHit::ModalInput);
        paint_row(
            frame.buffer_mut(),
            inner,
            &field_text(view, inner.width),
            if d.query.is_empty() {
                s.muted_style()
            } else {
                s.primary_style()
            },
        );
    }
    let row = rows(&mut area, 1);
    if d.kind == DrawerKind::Review {
        let items: Vec<_> = controls(row, view, list.reopen)
            .into_iter()
            .map(|(_, hit, label)| {
                let style = if hit == StudioHit::ModalItem(ADD) {
                    s.brand_pill_style(false)
                } else {
                    s.keycap_style()
                };
                (label, style, hit)
            })
            .collect();
        buttons(frame.buffer_mut(), hits, row, &items);
    } else {
        paint_row(frame.buffer_mut(), row, &list.summary, s.secondary_style())
    }
    let mut previous = None;
    let rows_with_heading: Vec<_> = list
        .rows
        .into_iter()
        .map(|(i, text)| {
            let heading = previous != Some(i);
            previous = Some(i);
            (i, text, heading)
        })
        .collect();
    for (row, (i, text, heading)) in area
        .rows()
        .zip(rows_with_heading.into_iter().skip(d.scroll))
    {
        let style = if i == d.selected {
            s.nav_selection()
        } else {
            s.primary_style()
        };
        let mut label_row = row;
        let mut edit_btn = None;
        if heading && d.kind == DrawerKind::Review && !view.read_only {
            let edit = if view.ui.ko { " 수정 " } else { " Edit " };
            let w = 6;
            if label_row.width > w + 4 {
                edit_btn = Some((trailing(&mut label_row, w), edit));
            }
        }
        paint_row(frame.buffer_mut(), label_row, &inline(&text), style);
        hits.push(label_row, StudioHit::ModalItem(i));
        if let Some((r, edit)) = edit_btn {
            paint_row(frame.buffer_mut(), r, edit, s.keycap_style());
            hits.push(r, StudioHit::CommentEdit(i));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::PathScope;
    use ratatui::crossterm::event::MouseEvent;

    #[test]
    fn folder_browser_never_leaves_the_root() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("root");
        std::fs::create_dir_all(root.join("inner"))?;
        DeckSession::blank()?.save_as(
            tmp.path().join("outside.pptx"),
            crate::session::SaveOptions::default(),
        )?;
        let mut app = StudioApp::blank(false, false)?;
        app.scope = PathScope::new(Some(&root))?;
        app.perform_action(ActionId::ToggleFilesDrawer);
        let canon = root.canonicalize()?;
        assert_eq!(app.ui.files_dir.as_deref(), Some(canon.as_path()));
        assert_eq!(app.ui.files_entries, [("inner".to_string(), true)]);
        assert!(browse_up(&mut app).is_err(), "no parent above --root");
        open_entry(&mut app, 0)?;
        assert_eq!(app.ui.files_dir, Some(canon.join("inner")));
        assert_eq!(app.ui.files_entries[0], ("..".to_string(), true));
        open_entry(&mut app, 0)?;
        assert_eq!(app.ui.files_dir.as_deref(), Some(canon.as_path()));
        let escape = open_path(&mut app, &tmp.path().join("outside.pptx"));
        assert!(escape.unwrap_err().to_string().contains("outside --root"));
        assert!(app.session.path().is_none());
        // A folder outside the root, however it got there, falls back to the root.
        app.ui.files_dir = Some(tmp.path().to_path_buf());
        list_dir(&mut app);
        assert_eq!(app.ui.files_dir.as_deref(), Some(canon.as_path()));
        assert_eq!(app.ui.files_entries, [("inner".to_string(), true)]);
        Ok(())
    }

    fn mouse(app: &mut StudioApp, rect: Rect, kind: MouseEventKind) -> Option<InputOutcome> {
        handle_event(
            app,
            &Event::Mouse(MouseEvent {
                kind,
                column: rect.x,
                row: rect.y,
                modifiers: KeyModifiers::NONE,
            }),
        )
    }

    #[test]
    fn review_buttons_edit_threads_and_plain_delete_only_edits_input() -> Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        app.perform_action(ActionId::ToggleReviewDrawer);
        let click = |app: &mut StudioApp, id| {
            app.render_pixel_rgba(Rect::new(0, 0, 150, 40), (8, 16))
                .unwrap();
            let rect = app
                .hits
                .find_rect(|h| *h == StudioHit::ModalItem(id))
                .unwrap();
            assert_eq!(
                mouse(app, rect, MouseEventKind::Down(MouseButton::Left)),
                Some(InputOutcome::Base)
            );
        };
        let slide = app.ui.selected_slide_id;
        handle_event(&mut app, &Event::Paste("Topic".into()));
        click(&mut app, ADD);
        for code in [KeyCode::Backspace, KeyCode::Delete] {
            handle_event(
                &mut app,
                &Event::Key(KeyEvent::new(code, KeyModifiers::NONE)),
            );
        }
        assert_eq!(app.session.deck().comments(slide)?[0].text, "Topic");
        handle_event(&mut app, &Event::Paste("Reply".into()));
        click(&mut app, REPLY);
        click(&mut app, RESOLVE);
        let thread = &app.session.deck().comments(slide)?[0];
        assert_eq!(thread.resolved, Some(true));
        assert_eq!(thread.replies[0].text, "Reply");
        click(&mut app, DELETE);
        assert!(app.session.deck().comments(slide)?.is_empty());
        handle_event(&mut app, &Event::Paste("Another".into()));
        click(&mut app, ADD);
        handle_event(
            &mut app,
            &Event::Key(KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL)),
        );
        assert!(app.session.deck().comments(slide)?.is_empty());
        Ok(())
    }

    #[test]
    fn file_results_scroll_independently_of_draft() -> Result<()> {
        let mut app = StudioApp::blank(false, true)?;
        app.draft = "Keep me".into();
        app.prepare_layout(Rect::new(0, 0, 80, 24), (1, 2));
        handle_event(
            &mut app,
            &Event::Key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)),
        );
        app.prepare_layout(Rect::new(0, 0, 80, 24), (1, 2));
        let rect = app.layout.right_drawer;
        assert!(!rect.is_empty());
        let d = app.right_drawer.as_mut().unwrap();
        assert_eq!(d.kind, DrawerKind::Files);
        d.file_hits = (0..50).map(|i| format!("file{i}")).collect();
        assert_eq!(
            mouse(&mut app, rect, MouseEventKind::ScrollDown),
            Some(InputOutcome::Base)
        );
        assert_eq!(app.right_drawer.as_ref().unwrap().scroll, 1);
        assert_eq!(
            mouse(&mut app, Rect::ZERO, MouseEventKind::ScrollDown),
            None
        );
        handle_event(&mut app, &Event::Paste("changed".into()));
        assert_eq!(app.right_drawer.as_ref().unwrap().scroll, 0);
        assert_eq!(app.draft, "Keep me");
        Ok(())
    }

    #[test]
    fn indexed_files_populate_before_typing_and_open_slide() -> Result<()> {
        if std::env::var_os("PPTX_DRAWER_INDEX_CHILD").is_none() {
            let dir = tempfile::tempdir()?;
            let status=std::process::Command::new(std::env::current_exe()?)
                .args(["--exact","studio::review_drawer::tests::indexed_files_populate_before_typing_and_open_slide","--nocapture"])
                .env("PPTX_DRAWER_INDEX_CHILD","1").env("PPTX_DATA_DIR",dir.path()).status()?;
            assert!(status.success());
            return Ok(());
        }
        let root = tempfile::tempdir()?;
        let path = root.path().join("deck_kr.pptx");
        std::fs::copy("tests/fixtures/deck_kr.pptx", &path)?;
        let mut app = StudioApp::new(DeckSession::open(&path)?, false, true);
        app.draft = "untouched".into();
        app.prepare_layout(Rect::new(0, 0, 80, 24), (1, 2));
        let ctrl_o = Event::Key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
        handle_event(&mut app, &ctrl_o);
        assert!(!index::default_db_path().exists());
        handle_event(&mut app, &ctrl_o);
        let mut db = index::open_index_rw(&index::default_db_path())?;
        index::index_root(&mut db, root.path())?;
        let toggle = ActionId::ToggleFilesDrawer;
        let button = Rect::new(1, 1, 5, 1);
        for palette in [false, true] {
            app.hits.clear();
            let hit = if palette {
                app.perform_action(ActionId::OpenPalette);
                StudioHit::ModalItem(toggle as usize)
            } else {
                StudioHit::Action(toggle)
            };
            app.hits.push(button, hit);
            mouse(&mut app, button, MouseEventKind::Down(MouseButton::Left));
            assert!(app.right_drawer.as_ref().unwrap().file_hits[0].contains("deck_kr.pptx"));
            handle_event(&mut app, &ctrl_o);
        }
        handle_event(&mut app, &ctrl_o);
        assert!(app.right_drawer.as_ref().unwrap().file_hits[0].contains("deck_kr.pptx"));
        handle_event(&mut app, &Event::Paste("다음".into()));
        assert!(app
            .right_drawer
            .as_ref()
            .unwrap()
            .file_hits
            .iter()
            .any(|label| label.contains("[Slide 2 · Body]")));
        assert_eq!(app.draft, "untouched");
        handle_event(
            &mut app,
            &Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        );
        assert_eq!(app.current_slide_id(), Some(257));
        Ok(())
    }
}
