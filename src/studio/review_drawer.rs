use super::{
    audit_drawer,
    chrome::{rows, Chrome},
    input::InputOutcome,
    ActionId, DrawerKind, EditMode, StudioApp, StudioFrameView, StudioHit,
};
use crate::{
    index::{self, SearchHit},
    session::DeckSession,
};
use anyhow::{ensure, Context, Result};
use bitefoundry_pixel_ui::{DrawCtx, UiFontRole};
use bitefoundry_pptx::{CommentAnchor, CommentEntry, CommentFormat, PptxEdit};
use bitefoundry_tui_chrome::{selection_offset, wrap_plain_text, Editor};
use bitefoundry_tui_mouse::HitMap;
use ratatui::{
    crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind},
    layout::Rect,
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
        drawer.selected + usize::from(height) + 2,
    )?)
}

fn label(hit: &SearchHit) -> String {
    match hit.slide_index {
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
    app.draft.clear();
    let hits = files(app)?;
    let drawer = app.right_drawer.as_mut().unwrap();
    drawer.selected = drawer.selected.min(hits.len().saturating_sub(1));
    if key == KeyCode::Enter {
        ensure!(!app.dirty, "Save changes before opening a deck");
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
        app.draft = hits.iter().map(label).collect::<Vec<_>>().join("\n");
    }
    Ok(())
}

fn modern(c: &CommentEntry) -> bool {
    c.format == CommentFormat::Modern365
}

fn review(app: &mut StudioApp, key: KeyEvent) -> Result<()> {
    use KeyCode::*;
    let slide_id = app.current_slide_id().context("Select a slide")?;
    let comments = app.session.deck().comments(slide_id)?;
    let drawer = app.right_drawer.as_mut().unwrap();
    navigate(&mut drawer.selected, comments.len(), key.code);
    if matches!(key.code, Up | Down) {
        return Ok(());
    }
    ensure!(!app.read_only, "writes disabled by --read-only");
    let current = || comments.get(drawer.selected).context("Select a comment");
    let thread = || {
        current().and_then(|c| {
            Some(c)
                .filter(|c| modern(c))
                .context("Select a modern thread")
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
    drawer.query.clear();
    app.editor = Editor::new(app.ui.ko);
    Ok(())
}

pub fn handle_event(app: &mut StudioApp, event: &Event) -> Option<InputOutcome> {
    use KeyCode::*;
    if !matches!(app.ui.edit_mode, EditMode::Normal)
        || app
            .right_drawer
            .as_ref()
            .is_some_and(|drawer| !handles(drawer.kind))
    {
        return None;
    }
    if matches!(event,Event::Key(k) if k.modifiers.contains(KeyModifiers::CONTROL) && matches!(k.code,Char('o'|'O')))
        && !app.dirty
        && !app.text_ui
    {
        app.perform_action(ActionId::ToggleFilesDrawer);
        app.editor = Editor::new(app.ui.ko);
        app.draft.clear();
        if app.right_drawer.is_some() {
            if let Err(e) = quick_open(app, Null) {
                app.toasts.error(e.to_string())
            }
        }
        return Some(InputOutcome::Base);
    }
    let kind = app.right_drawer.as_ref()?.kind;
    if matches!(event,Event::Key(k) if k.code==Esc) {
        app.right_drawer = None;
        app.cancel_inline_edit();
        return Some(InputOutcome::Base);
    }
    if kind == DrawerKind::Audit {
        return audit_drawer::handle_event(app, event);
    }
    let click = clicked(app, event);
    let drawer = app.right_drawer.as_mut()?;
    let files = kind == DrawerKind::Files;
    let key = match event {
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
                    && (k.code == Delete && drawer.query.is_empty()
                        || matches!(k.code, Char('r' | 'R'))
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

pub fn paint(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
    mut area: Rect,
) {
    let Some(drawer) = view.right_drawer.filter(|drawer| handles(drawer.kind)) else {
        return;
    };
    let toggle = action(drawer.kind);
    ctx.surf.clear(view.palette.chrome_drawer);
    // ModalItem also identifies palette entries. Never expose drawer hits to a modal.
    let mut inactive = HitMap::new();
    let active = matches!(view.ui.edit_mode, EditMode::Normal);
    let mut bar = Chrome::new(view, area, ctx, if active { hits } else { &mut inactive });
    bar.register(area, StudioHit::ModalBackdrop);
    bar.register(
        Rect {
            height: area.height.min(1),
            ..area
        },
        StudioHit::Action(toggle),
    );
    bar.center(
        rows(&mut area, 1),
        toggle.label(view.ui.ko),
        view.palette.ink,
        UiFontRole::Primary,
    );
    if drawer.kind == DrawerKind::Audit {
        return audit_drawer::paint(view, &mut bar, area);
    }
    if !active {
        return;
    }
    let start = view
        .editor
        .scroll_start(&drawer.query, area.width.saturating_sub(4));
    bar.label(
        rows(&mut area, 1),
        &format!("› {}", &drawer.query[start..]),
        view.palette.accent,
        UiFontRole::Primary,
    );
    if drawer.kind == DrawerKind::Files {
        bar.label(
            rows(&mut area, 1),
            "↑↓ Select · Enter Open",
            view.palette.ink,
            UiFontRole::Secondary,
        );
        let labels: Vec<_> = view.draft.lines().collect();
        if labels.is_empty() {
            bar.label(
                rows(&mut area, 1),
                "Type a path or run pptx index .",
                view.palette.ink,
                UiFontRole::Secondary,
            );
        }
        let offset = selection_offset(
            drawer.selected,
            labels.len(),
            area.height as usize,
            drawer.scroll,
        );
        for (i, line) in labels
            .iter()
            .enumerate()
            .skip(offset)
            .take(area.height as usize)
        {
            bar.button(
                rows(&mut area, 1),
                StudioHit::ModalItem(i),
                line,
                i == drawer.selected,
            )
        }
        return;
    }
    let Some(slide) = view.deck.slides().get(view.active_slide_index) else {
        return;
    };
    let Ok(comments) = view.deck.comments(slide.slide_id) else {
        return;
    };
    let selected = drawer.selected.min(comments.len().saturating_sub(1));
    bar.label(
        rows(&mut area, 1),
        "Enter Add · Del Delete",
        view.palette.ink,
        UiFontRole::Secondary,
    );
    if comments.get(selected).is_some_and(modern) {
        bar.label(
            rows(&mut area, 1),
            "Ctrl+R Reply",
            view.palette.ink,
            UiFontRole::Secondary,
        );
        let toggle = if comments[selected].resolved == Some(true) {
            "Ctrl+Enter Reopen"
        } else {
            "Ctrl+Enter Resolve"
        };
        bar.label(
            rows(&mut area, 1),
            toggle,
            view.palette.ink,
            UiFontRole::Secondary,
        );
    }
    let mut threads = Vec::new();
    let mut used = 0;
    for (i, c) in comments.iter().enumerate() {
        let mut lines = Vec::new();
        for item in std::iter::once(c).chain(&c.replies) {
            let text = if item.id == c.id {
                item.text.clone()
            } else {
                format!("↳ {} · {}", item.author, item.text)
            };
            lines.extend(wrap_plain_text(&text, usize::from(area.width.max(1))));
        }
        if i <= selected {
            used += lines.len() + 1
        }
        threads.push(lines);
        if i >= selected + area.height as usize {
            break;
        }
    }
    // Keep the selected thread visible even when previous replies wrap.
    let mut offset = 0;
    while offset < selected && used > area.height as usize {
        used -= threads[offset].len() + 1;
        offset += 1;
    }
    for (i, lines) in threads.iter().enumerate().skip(offset) {
        let c = &comments[i];
        let state = if c.resolved == Some(true) { "✓ " } else { "" };
        bar.button(
            rows(&mut area, 1),
            StudioHit::ModalItem(i),
            &format!("{state}{}", c.author),
            i == selected,
        );
        for line in lines {
            if area.is_empty() {
                return;
            }
            let row = rows(&mut area, 1);
            bar.label(row, line, view.palette.ink, UiFontRole::Secondary);
            bar.register(row, StudioHit::ModalItem(i));
        }
    }
}
