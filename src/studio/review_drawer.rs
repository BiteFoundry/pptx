use super::{
    audit_drawer,
    chrome::{columns, rows, Chrome},
    input::InputOutcome,
    ActionId, DrawerKind, EditMode, StudioApp, StudioFrameView, StudioHit,
};
use crate::{
    index::{self, SearchHit, SearchMatchKind},
    session::DeckSession,
};
use anyhow::{ensure, Context, Result};
use bitefoundry_pixel_ui::{DrawCtx, UiFontRole};
use bitefoundry_pptx::{CommentAnchor, CommentEntry, CommentFormat, PptxEdit};
use bitefoundry_runtime::sanitize_terminal_inline as inline;
use bitefoundry_tui_chrome::{fill_surface, wrap_plain_text, Editor};
use bitefoundry_tui_mouse::HitMap;
use ratatui::{
    crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind},
    layout::{Margin, Rect},
    widgets::Block,
    Frame,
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
    let mut root = app.scope.resolve(".")?;
    if root.is_relative() {
        if let Some(parent) = app.session.path().and_then(|p| p.parent()) {
            root = parent.to_owned()
        }
    }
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
        app.right_drawer = None;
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
        if let Err(e) = quick_open(app, KeyCode::Null) {
            app.toasts.error(e.to_string())
        }
    }
}

fn modern(c: &CommentEntry) -> bool {
    c.format == CommentFormat::Modern365
}

fn review(app: &mut StudioApp, key: KeyEvent) -> Result<()> {
    use KeyCode::*;
    let ko = app.ui.ko;
    let slide_id = app.current_slide_id().context(if ko {
        "슬라이드를 선택하세요"
    } else {
        "Select a slide"
    })?;
    let comments = app.session.deck().comments(slide_id)?;
    let drawer = app.right_drawer.as_mut().unwrap();
    navigate(&mut drawer.selected, comments.len(), key.code);
    if matches!(key.code, Up | Down) {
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
    let current = || {
        comments.get(drawer.selected).context(if ko {
            "댓글을 선택하세요"
        } else {
            "Select a comment"
        })
    };
    let thread = || {
        current().and_then(|c| {
            Some(c).filter(|c| modern(c)).context(if ko {
                "최신 형식의 댓글을 선택하세요"
            } else {
                "Select a modern thread"
            })
        })
    };
    let author = String::from("Studio");
    let text = drawer.query.trim().to_owned();
    let edit = match key.code {
        Delete => PptxEdit::DeleteComment {
            slide_id,
            id: current()?.id.clone(),
        },
        Enter if key.modifiers.contains(KeyModifiers::CONTROL) => {
            let comment = thread()?;
            PptxEdit::ResolveComment {
                slide_id,
                id: comment.id.clone(),
                resolved: !comment.resolved.unwrap_or(false),
            }
        }
        _ if text.is_empty() => return Ok(()),
        Char('r' | 'R') => PptxEdit::ReplyComment {
            slide_id,
            id: thread()?.id.clone(),
            author,
            text,
        },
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
    app.apply_deck_edits(std::slice::from_ref(&edit), None)?;
    let drawer = app.right_drawer.as_mut().unwrap();
    if matches!(edit, PptxEdit::AddComment { .. }) {
        drawer.selected = comments.len()
    }
    if matches!(edit, PptxEdit::DeleteComment { .. }) {
        drawer.selected = drawer.selected.min(comments.len().saturating_sub(2))
    }
    if matches!(
        edit,
        PptxEdit::AddComment { .. } | PptxEdit::ReplyComment { .. }
    ) {
        drawer.query.clear();
        app.editor = Editor::new(app.ui.ko);
    }
    Ok(())
}

pub fn handle_event(app: &mut StudioApp, event: &Event) -> Option<InputOutcome> {
    use KeyCode::*;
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
        app.editor = Editor::new(app.ui.ko);
        populate_files(app);
        return Some(InputOutcome::Base);
    }
    if !matches!(app.ui.edit_mode, EditMode::Normal) {
        return None;
    }
    let kind = app.right_drawer.as_ref()?.kind;
    if matches!(event,Event::Key(k) if k.code==Esc) {
        app.right_drawer = None;
        app.editor = Editor::new(app.ui.ko);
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
    }
}

const DELETE: usize = usize::MAX;
const RESOLVE: usize = DELETE - 1;
const REPLY: usize = DELETE - 2;
const ADD: usize = DELETE - 3;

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
            if let Some(slide) = view.deck.slides().get(view.active_slide_index) {
                let comments = match view.deck.comments(slide.slide_id) {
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
                for (i, c) in comments.iter().enumerate() {
                    let resolved = c.resolved == Some(true);
                    if i == selected {
                        reopen = resolved
                    }
                    let state = if resolved { "✓ " } else { "" };
                    rows.push((i, format!("{state}{}", c.author)));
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
            }
            (String::new(), rows)
        }
        DrawerKind::Format => unreachable!(),
    };
    List {
        summary,
        rows,
        reopen,
    }
}

fn scroll_to_selection(app: &mut StudioApp, area: Rect, wheel: bool) {
    let Some(d) = app.right_drawer.as_ref() else {
        return;
    };
    let list = list(&app.frame_view(), area.width.saturating_sub(2));
    let height = usize::from(
        area.height
            .saturating_sub(if d.kind == DrawerKind::Audit { 2 } else { 5 })
            .max(1),
    );
    let d = app.right_drawer.as_mut().unwrap();
    d.scroll = d.scroll.min(list.rows.len().saturating_sub(height));
    if wheel {
        let visible = &list.rows[d.scroll..list.rows.len().min(d.scroll + height)];
        if let (Some(first), Some(last)) = (visible.first(), visible.last()) {
            d.selected = d.selected.clamp(first.0, last.0);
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
    let labels = if view.ui.ko {
        [
            "추가",
            "답글",
            if reopen { "다시 열기" } else { "해결" },
            "삭제",
        ]
    } else {
        [
            "Add",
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
        return match (view.ui.ko, drawer.kind == DrawerKind::Files) {
            (true, true) => "▏파일 검색…",
            (false, true) => "▏Search files…",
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
    let row = rows(&mut area, 1);
    if d.kind == DrawerKind::Review {
        for (r, hit, label) in controls(row, view, list.reopen) {
            bar.button(r, hit, label, hit == StudioHit::ModalItem(ADD))
        }
    } else {
        bar.label(row, &list.summary, p.ink, UiFontRole::Secondary)
    }
    for (row, (i, text)) in area.rows().zip(list.rows.into_iter().skip(d.scroll)) {
        bar.register(row, StudioHit::ModalItem(i));
        if i == d.selected {
            bar.ctx.surf.fill_rect(bar.px(row), p.accent_soft)
        }
        bar.label(
            row,
            &inline(&text),
            if i == d.selected { p.accent } else { p.ink },
            UiFontRole::Secondary,
        );
    }
}

pub(super) fn render_text_drawer(
    frame: &mut Frame<'_>,
    area: Rect,
    view: &StudioFrameView<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    use super::text_ui::paint_row;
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
        for (r, hit, label) in controls(row, view, list.reopen) {
            paint_row(
                frame.buffer_mut(),
                r,
                label,
                if hit == StudioHit::ModalItem(ADD) {
                    s.brand_pill_style(false)
                } else {
                    s.keycap_style()
                },
            );
            hits.push(r, hit)
        }
    } else {
        paint_row(frame.buffer_mut(), row, &list.summary, s.secondary_style())
    }
    for (row, (i, text)) in area.rows().zip(list.rows.into_iter().skip(d.scroll)) {
        paint_row(
            frame.buffer_mut(),
            row,
            &inline(&text),
            if i == d.selected {
                s.nav_selection()
            } else {
                s.primary_style()
            },
        );
        hits.push(row, StudioHit::ModalItem(i));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::MouseEvent;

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
        let rect = app.layout.right_drawer_overlay.unwrap();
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
