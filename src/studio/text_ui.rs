//! Cell projection of the shared Studio state. All hits use terminal coordinates.
use super::{actions, ActionId, EditMode, RibbonTabId, StudioFrameView, StudioHit};
use crate::audit::plain;
use bitefoundry_pptx::{BulletSpec, GraphicFrameKind, ShapeKind, ShapeNode, TableData};
use bitefoundry_runtime::{sanitize_terminal_inline as inline, sanitize_terminal_text};
use bitefoundry_tui_chrome::{
    apply_backdrop_scrim, centered_modal_rect, draw_elevated_card, fill_surface,
    render_confirm_modal_with_layout, render_palette_modal, selection_offset, truncate_width,
    wrap_plain_text, Editor, FrameStyles,
};
use bitefoundry_tui_mouse::HitMap;
use ratatui::{
    buffer::Buffer,
    layout::{Margin, Rect},
    style::Style,
    widgets::{Paragraph, Wrap},
    Frame,
};
use unicode_width::UnicodeWidthStr;
use StudioHit::*;

type Hits = HitMap<StudioHit>;

fn paint_row(buf: &mut Buffer, row: Rect, label: &str, style: Style) {
    buf.set_style(row, style);
    buf.set_stringn(row.x, row.y, label, row.width as usize, style);
}

// Divide a short row among all controls, giving spare cells back to longer labels.
fn buttons(buf: &mut Buffer, hits: &mut Hits, row: Rect, items: &[(&str, Style, StudioHit)]) {
    let mut x = row.x;
    let mut cap = items.iter().map(|(s, ..)| s.width() + 2).max().unwrap_or(0);
    while items
        .iter()
        .map(|(s, ..)| (s.width() + 2).min(cap))
        .sum::<usize>()
        > row.width as usize
    {
        cap -= 1;
    }
    for &(label, style, hit) in items {
        let w = (label.width() + 2).min(cap) as u16;
        if w == 0 {
            break;
        }
        let rect = Rect::new(x, row.y, w, 1);
        let pad = u16::from(w > 2);
        let label = truncate_width(label, (w - pad) as usize);
        buf.set_style(rect, style);
        buf.set_stringn(x + pad, row.y, label, (w - pad) as usize, style);
        hits.push(rect, hit);
        x += w;
    }
}

fn top(buf: &mut Buffer, view: &StudioFrameView<'_>, hits: &mut Hits) {
    let s = &view.styles;
    let ko = view.ui.ko;
    let area = view.layout.top;
    buf.set_style(area, s.header_style());
    let Some(row) = area.rows().next() else {
        return;
    };
    let mut quick = row;
    let play = if ko { "F5 재생" } else { "F5 Play" };
    let controls = [
        ActionId::Undo,
        ActionId::Redo,
        ActionId::Save,
        ActionId::PlayFromStart,
    ]
    .map(|a| {
        if a == ActionId::PlayFromStart {
            (play, s.brand_pill_style(false), Action(a))
        } else {
            (a.label(ko), s.primary_style(), Action(a))
        }
    });
    let reserve = controls.iter().map(|a| a.0.width() + 2).sum::<usize>();
    quick.width = (reserve as u16).min(row.width.saturating_sub(12));
    quick.x = row.right() - quick.width;
    let title = format!(" PPTX  {}", view.deck_title);
    let width = (row.width - quick.width).saturating_sub(if view.dirty { 3 } else { 0 });
    buf.set_stringn(
        row.x,
        row.y,
        truncate_width(&title, width as usize),
        width as usize,
        s.title(true),
    );
    if view.dirty {
        buf.set_stringn(row.x + width, row.y, " * ", 3, s.warn_pill_style());
    }
    buttons(buf, hits, quick, &controls);
    let mut ribbon = area.rows().skip(view.layout.title_rows as usize);
    let Some(tabs) = ribbon.next() else { return };
    let tabs_data = RibbonTabId::ALL.map(|tab| {
        let style = if tab == view.ui.active_tab {
            s.nav_selection()
        } else {
            s.secondary_style()
        };
        (tab.label(ko), style, RibbonTab(tab))
    });
    buttons(buf, hits, tabs, &tabs_data);
    let items: Vec<_> = actions::tab_actions(view.ui.active_tab)
        .map(|a| (a.label(ko), s.primary_style(), Action(a.id)))
        .collect();
    let columns = items.len().div_ceil((view.layout.ribbon_rows - 1) as usize);
    for (row, group) in ribbon.zip(items.chunks(columns)) {
        buf.set_style(row, s.surface_bar_style());
        buttons(buf, hits, row, group);
    }
}

fn outline(buf: &mut Buffer, view: &StudioFrameView<'_>, hits: &mut Hits, area: Rect) {
    let s = &view.styles;
    buf.set_style(area, s.sidebar_style());
    let mut rows = area.rows();
    let Some(header) = rows.next() else { return };
    let label = if !view.ui.filmstrip_open {
        " »"
    } else if view.ui.ko {
        " « 슬라이드"
    } else {
        " « Slides"
    };
    paint_row(buf, header, label, s.title(false));
    hits.push(header, FilmstripToggle);
    if !view.ui.filmstrip_open {
        return;
    }
    for slide in view.deck.slides().iter().skip(view.ui.filmstrip_scroll) {
        if let Some(section) = view
            .deck
            .sections()
            .iter()
            .find(|sec| sec.slide_ids.first() == Some(&slide.slide_id))
        {
            let Some(row) = rows.next() else { break };
            paint_row(
                buf,
                row,
                &format!(" ▾ {}", inline(&section.name)),
                s.accent_bold_style(),
            );
        }
        let Some(row) = rows.next() else { break };
        let title = slide
            .title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or("(Untitled)");
        let hidden = if slide.hidden { "[H] " } else { "" };
        let style = if slide.index == view.active_slide_index {
            s.nav_selection()
        } else if slide.hidden {
            s.muted_style()
        } else {
            s.primary_style()
        };
        let label = format!(" {} {hidden}{}", slide.index + 1, inline(title));
        paint_row(buf, row, &truncate_width(&label, row.width as usize), style);
        hits.push(row, FilmstripSlide(slide.slide_id));
    }
}

fn table_preview(table: &TableData, width: usize) -> Vec<String> {
    let cols = table.cols_emu.len().min(width.saturating_sub(1) / 3);
    if cols == 0 {
        return vec!["Table".into()];
    }
    let cell = ((width - 1) / cols - 1).min(20);
    let rule = |left: char, mid: char, right: char| {
        let part = "─".repeat(cell);
        format!("{left}{}{right}", vec![part; cols].join(&mid.to_string()))
    };
    let mut lines = vec![rule('┌', '┬', '┐')];
    for row in &table.rows {
        let mut line = String::from("│");
        for i in 0..cols {
            let value = row.cells.get(i).map(|c| plain(&c.text)).unwrap_or_default();
            let value = truncate_width(&inline(&value), cell);
            line.push_str(&value);
            line.push_str(&" ".repeat(cell - value.width()));
            line.push('│');
        }
        lines.push(line);
    }
    lines.push(rule('└', '┴', '┘'));
    lines
}

fn shape_rows(shapes: &[ShapeNode], width: usize, depth: usize, rows: &mut Vec<(u32, String)>) {
    let indent = "  ".repeat(depth);
    let available = width.saturating_sub(indent.len());
    for shape in shapes {
        let name = inline(&shape.name);
        let mut push = |text: String| rows.push((shape.id, format!("{indent}{text}")));
        match &shape.kind {
            ShapeKind::Shape {
                text: Some(body), ..
            } if !body.paragraphs.is_empty() => {
                let mut counters = [0u32; 9];
                for p in &body.paragraphs {
                    let level = usize::from(p.level).min(8);
                    counters[level + 1..].fill(0);
                    let bullet = match &p.style.bullet {
                        Some(BulletSpec::Char(c)) => format!("{} ", inline(c)),
                        Some(BulletSpec::AutoNum { start_at, .. }) => {
                            counters[level] = counters[level].saturating_add(1).max(*start_at);
                            format!("{}. ", counters[level])
                        }
                        _ => String::new(),
                    };
                    let text: String = p.runs.iter().map(|r| r.text.as_str()).collect();
                    let line = format!(
                        "{}{bullet}{}",
                        "  ".repeat(level),
                        sanitize_terminal_text(&text)
                    );
                    for line in wrap_plain_text(&line, available) {
                        push(line);
                    }
                }
            }
            ShapeKind::Shape { .. } => push(format!("◇ {name}")),
            ShapeKind::Picture {
                part_path,
                svg_part_path,
                ..
            } => {
                let path = if part_path.is_empty() {
                    svg_part_path.as_deref().unwrap_or(&name)
                } else {
                    part_path
                };
                let file = path.rsplit('/').next().unwrap_or(path);
                let alt = shape
                    .alt_desc
                    .as_deref()
                    .or(shape.alt_title.as_deref())
                    .unwrap_or("");
                push(format!("Picture · {}  {}", inline(file), inline(alt)));
            }
            ShapeKind::Connector { .. } => push(format!("Connector · {name}")),
            ShapeKind::Group { children, .. } => {
                push(format!("Group · {name}"));
                shape_rows(children, width, depth + 1, rows);
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::Table(t)) => {
                for line in table_preview(t, available) {
                    push(line);
                }
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::Chart(c)) => {
                let title = inline(c.title.as_deref().unwrap_or(&name));
                push(format!(
                    "{:?} chart · {title} · {} series",
                    c.kind,
                    c.series.len()
                ));
            }
            ShapeKind::GraphicFrame(_) => push(format!("Object · {name}")),
        }
    }
}

fn slide_label(view: &StudioFrameView<'_>) -> String {
    let total = view.deck.slides().len();
    let n = (view.active_slide_index + 1).min(total);
    format!("Slide {n}/{total}")
}

fn canvas(buf: &mut Buffer, view: &StudioFrameView<'_>, hits: &mut Hits, area: Rect) {
    let s = &view.styles;
    hits.push(area, CanvasStage);
    let mut rows = area.rows();
    let Some(header) = rows.next() else { return };
    let Some(slide) = view.deck.slides().get(view.active_slide_index) else {
        return;
    };
    let hidden = if slide.hidden { " [H]" } else { "" };
    let label = format!(
        " {}{hidden}  ·  {}",
        slide_label(view),
        inline(&view.active_layout_name)
    );
    paint_row(buf, header, &label, s.title(true));
    let mut lines = Vec::new();
    match view.deck.shapes(slide.slide_id) {
        Ok(shapes) => shape_rows(
            &shapes,
            area.width.saturating_sub(2) as usize,
            0,
            &mut lines,
        ),
        Err(err) => {
            if let Some(row) = rows.next() {
                paint_row(buf, row, &inline(&err.to_string()), s.error_style());
            }
            return;
        }
    }
    let selected = lines
        .iter()
        .position(|(id, _)| Some(*id) == view.ui.selected_shape_id)
        .unwrap_or(0);
    let visible = area.height.saturating_sub(1) as usize;
    let skip = if selected < visible {
        0
    } else {
        selected.min(lines.len().saturating_sub(visible))
    };
    for (row, (id, text)) in rows.zip(lines.into_iter().skip(skip)) {
        let style = if Some(id) == view.ui.selected_shape_id {
            s.selection()
        } else {
            s.primary_style()
        };
        paint_row(buf, row, &format!("  {text}"), style);
        hits.push(row, CanvasShape(id));
    }
}

fn status(buf: &mut Buffer, view: &StudioFrameView<'_>, hits: &mut Hits) {
    let s = &view.styles;
    let area = view.layout.status;
    let Some(mut row) = area.rows().next() else {
        return;
    };
    buf.set_style(area, s.surface_bar_style());
    let zoom = if view.ui.zoom_fit {
        "Fit".into()
    } else {
        format!("{:.0}%", view.ui.zoom * 100.)
    };
    let normal = s.primary_style();
    let controls = [
        ("F5 Play", s.accent_bold_style(), StatusPlay),
        ("F6 Pixel", normal, Action(ActionId::ToggleTextUi)),
        ("−", normal, StatusZoomOut),
        (&zoom, normal, StatusZoomFit),
        ("+", normal, StatusZoomIn),
        (
            if view.ui.ko { "KO" } else { "EN" },
            s.keycap_style(),
            StatusLang,
        ),
        (
            if view.ui.dark { "Dark" } else { "Light" },
            normal,
            StatusTheme,
        ),
    ];
    let reserve: usize = controls.iter().map(|c| c.0.width() + 2).sum();
    let width = row
        .width
        .saturating_sub(reserve as u16)
        .max(row.width.min(11));
    let label = format!(" {} ", slide_label(view));
    let (x, _) = buf.set_stringn(row.x, row.y, label, width as usize, normal);
    let end = row.x + width;
    let badge = truncate_width(&inline(view.status_label()), (end - x) as usize);
    buf.set_string(x, row.y, badge, s.tag_pill_style());
    row.x = end;
    row.width -= width;
    buttons(buf, hits, row, &controls);
}

// The shared editor owns composition. A draw-only copy of its caret keeps this view immutable.
fn input(frame: &mut Frame<'_>, view: &StudioFrameView<'_>, field: Rect, multiline: bool) {
    let draft = sanitize_terminal_text(view.draft);
    let mut editor = Editor::new(view.editor.hangul);
    editor.caret = view.editor.caret.min(draft.len());
    editor.draw(
        frame.buffer_mut(),
        field,
        &draft,
        &FrameStyles::from_semantic(&view.styles),
        true,
        multiline,
    );
    if let Some(cursor) = editor.cursor {
        frame.set_cursor_position(cursor);
    }
}

fn notes(frame: &mut Frame<'_>, view: &StudioFrameView<'_>, hits: &mut Hits, area: Rect) {
    let Some(divider) = area.rows().next() else {
        return;
    };
    let s = &view.styles;
    let label = if view.ui.ko {
        " ▾ 발표자 노트"
    } else {
        " ▾ Speaker notes"
    };
    let editing = matches!(
        view.ui.edit_mode,
        EditMode::InlineText { is_notes: true, .. }
    );
    paint_row(frame.buffer_mut(), divider, label, s.title(editing));
    hits.push(divider, NotesDivider);
    let field = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
    hits.push(field, NotesArea);
    if editing {
        input(frame, view, field, true);
    } else {
        let text = sanitize_terminal_text(&view.active_notes);
        frame.render_widget(
            Paragraph::new(text)
                .wrap(Wrap { trim: false })
                .style(s.composer_style()),
            field,
        );
    }
}

fn modal(frame: &mut Frame<'_>, view: &StudioFrameView<'_>, hits: &mut Hits) {
    let s = &view.styles;
    let area = frame.area();
    let ko = view.ui.ko;
    let mode = &view.ui.edit_mode;
    if matches!(mode, EditMode::Normal)
        || matches!(mode, EditMode::InlineText { is_notes: true, .. })
            && view.layout.notes.height > 1
    {
        return;
    }
    hits.push(area, ModalBackdrop);
    let (title, height) = match mode {
        EditMode::Confirm(spec) => {
            let layout = render_confirm_modal_with_layout(frame.buffer_mut(), area, spec, s);
            hits.push(layout.ok_button, ModalConfirm(true));
            hits.push(layout.cancel_button, ModalConfirm(false));
            return;
        }
        EditMode::Palette(state) => {
            let card = render_palette_modal(frame.buffer_mut(), area, state, s);
            let inner = card.inner(Margin::new(1, 1));
            if inner.is_empty() {
                return;
            }
            let col = (3 + state.query.width()).min(inner.width as usize - 1);
            frame.set_cursor_position((inner.x + col as u16, inner.y));
            let indices = state.filtered_indices();
            let visible = inner.height.saturating_sub(2) as usize;
            let offset = selection_offset(state.selected, indices.len(), visible, 0);
            for (row, index) in inner.rows().skip(2).zip(indices.into_iter().skip(offset)) {
                hits.push(row, ModalItem(index));
            }
            return;
        }
        EditMode::InlineText { label, .. } => (label.as_str(), 12),
        EditMode::OpenPath => (ActionId::OpenDeck.label(ko), 3),
        EditMode::SaveAs => (ActionId::SaveAs.label(ko), 3),
        EditMode::InsertPicturePath => (ActionId::InsertPicture.label(ko), 3),
        EditMode::InsertLinkUrl => (ActionId::InsertHyperlink.label(ko), 3),
        EditMode::Export(state) => (super::export_dialog::title(state, ko), 3),
        EditMode::Help => (ActionId::OpenHelp.label(ko), 24),
        EditMode::Normal => unreachable!(),
    };
    apply_backdrop_scrim(frame.buffer_mut(), area, s.tokens());
    let card = centered_modal_rect(area, 70, height);
    let inner = draw_elevated_card(
        frame.buffer_mut(),
        card,
        title,
        None,
        &FrameStyles::from_semantic(s),
    );
    if matches!(mode, EditMode::Help) {
        let shortcuts = actions::ACTIONS.iter().filter(|a| !a.shortcut.is_empty());
        for (row, action) in inner.rows().zip(shortcuts) {
            let label = format!(" {:<15} {}", action.shortcut, action.label(ko));
            paint_row(frame.buffer_mut(), row, &label, s.primary_style());
            hits.push(row, ModalItem(action.id as usize));
        }
    } else {
        if matches!(mode, EditMode::Export(_)) {
            use super::export_dialog::{export_hit_id, ExportHit};
            hits.push(inner, ModalItem(export_hit_id(ExportHit::Path)));
        }
        input(
            frame,
            view,
            inner,
            matches!(mode, EditMode::InlineText { .. }),
        );
    }
}

pub fn draw_text_ui(
    frame: &mut Frame<'_>,
    view: &StudioFrameView<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    hits.clear();
    let area = frame.area();
    if area.is_empty() {
        return;
    }
    let mut layout = view.layout;
    // On compact screens share the canvas with the drawer so text stays readable.
    if let Some(drawer) = layout.filmstrip_overlay {
        let extra = drawer
            .width
            .min((area.width / 3).saturating_sub(layout.left.width));
        layout.left.width += extra;
        for panel in [&mut layout.canvas, &mut layout.notes] {
            let offset = extra.min(panel.width);
            panel.x += offset;
            panel.width -= offset;
        }
    }
    let buf = frame.buffer_mut();
    fill_surface(buf, area, view.styles.canvas_style());
    top(buf, view, hits);
    outline(buf, view, hits, layout.left);
    canvas(buf, view, hits, layout.canvas);
    status(buf, view, hits);
    notes(frame, view, hits, layout.notes);
    if let Some(drawer) = view.right_drawer {
        let rect = layout.right_drawer_overlay.unwrap_or(layout.right_drawer);
        fill_surface(frame.buffer_mut(), rect, view.styles.canvas_style());
        if drawer.kind == super::DrawerKind::Format {
            super::format_drawer::render_text(frame, rect, view, hits);
        } else if !rect.is_empty() {
            let action = super::review_drawer::action(drawer.kind);
            paint_row(
                frame.buffer_mut(),
                rect,
                action.label(view.ui.ko),
                view.styles.primary_style(),
            );
            hits.push(rect, Action(action));
        }
    }
    modal(frame, view, hits);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        session::DeckSession,
        studio::{StudioApp, StudioLayout},
    };
    use ratatui::{backend::TestBackend, Terminal};

    fn draw(app: &mut StudioApp, w: u16, h: u16) -> anyhow::Result<(String, Hits)> {
        let area = Rect::new(0, 0, w, h);
        app.layout = StudioLayout::compute(area, &app.ui);
        let mut term = Terminal::new(TestBackend::new(w, h))?;
        let mut hits = Hits::new();
        term.draw(|frame| draw_text_ui(frame, &app.frame_view(), &mut hits))?;
        assert!(hits
            .entries()
            .iter()
            .all(|(r, _)| r.intersection(area) == *r));
        if area.is_empty() {
            assert!(hits.is_empty());
        }
        if w >= 40
            && matches!(
                app.ui.edit_mode,
                EditMode::InlineText { .. }
                    | EditMode::OpenPath
                    | EditMode::SaveAs
                    | EditMode::Palette(_)
            )
        {
            let cursor = term.get_cursor_position()?;
            assert!(area.contains(cursor) && cursor.y > 0);
        }
        let mut text = String::new();
        for row in area.rows() {
            let mut x = 0;
            while x < w {
                let symbol = term.backend().buffer()[(x, row.y)].symbol();
                text.push_str(symbol);
                x += symbol.width().max(1) as u16;
            }
            text.push('\n');
        }
        Ok((text, hits))
    }

    #[test]
    fn text_workspace_and_modals_fit_each_size() -> anyhow::Result<()> {
        let kr = DeckSession::open("tests/fixtures/deck_kr.pptx")?;
        for mut app in [
            StudioApp::new(kr, true, true),
            StudioApp::blank(false, true)?,
        ] {
            for (w, h) in [
                (0, 0),
                (2, 1),
                (4, 3),
                (5, 18),
                (40, 12),
                (80, 24),
                (160, 45),
            ] {
                let (text, hits) = draw(&mut app, w, h)?;
                if w >= 40 {
                    let has = |hit| hits.find_rect(|h| *h == hit).is_some();
                    for tab in RibbonTabId::ALL {
                        assert!(has(RibbonTab(tab)));
                    }
                    for a in actions::tab_actions(app.ui.active_tab) {
                        assert!(has(Action(a.id)));
                    }
                    assert!(has(FilmstripSlide(app.ui.selected_slide_id)) && has(CanvasStage));
                    for hit in [
                        StatusPlay,
                        Action(ActionId::ToggleTextUi),
                        StatusLang,
                        StatusTheme,
                        StatusZoomIn,
                        StatusZoomOut,
                        StatusZoomFit,
                    ] {
                        assert!(has(hit), "{hit:?}");
                    }
                    if w >= 80 {
                        assert!(has(NotesDivider) && has(NotesArea));
                        if app.ui.ko {
                            assert!(text.contains("매출") && text.contains("발표자 메모"));
                            assert!(hits.find_rect(|h| matches!(h, CanvasShape(_))).is_some());
                        }
                    }
                }
                for action in [
                    ActionId::EditTitle,
                    ActionId::EditNotes,
                    ActionId::OpenDeck,
                    ActionId::SaveAs,
                    ActionId::OpenPalette,
                    ActionId::OpenHelp,
                    ActionId::Quit,
                ] {
                    app.dirty = action == ActionId::Quit;
                    app.perform_action(action);
                    if matches!(app.ui.edit_mode, EditMode::InlineText { .. }) {
                        app.draft = "첫 줄\n수정 중".into();
                        app.editor.caret = app.draft.len();
                    }
                    let (text, hits) = draw(&mut app, w, h)?;
                    if w >= 40 {
                        if matches!(action, ActionId::EditNotes | ActionId::EditTitle) {
                            assert!(text.contains("수정"));
                        }
                        if action != ActionId::EditNotes || app.layout.notes.is_empty() {
                            assert_eq!(hits.hit(0, 0), Some(ModalBackdrop));
                        }
                        if let EditMode::Palette(state) = &app.ui.edit_mode {
                            let selected = state.selected_entry_index().unwrap();
                            let row = hits.find_rect(|h| *h == ModalItem(selected)).unwrap();
                            assert_eq!(hits.hit(row.x, row.y), Some(ModalItem(selected)));
                            assert!(text.contains(&state.entries[selected].label));
                        }
                        if action == ActionId::Quit && w >= 80 {
                            for yes in [false, true] {
                                let r = hits.find_rect(|h| *h == ModalConfirm(yes)).unwrap();
                                assert_eq!(hits.hit(r.x, r.y), Some(ModalConfirm(yes)));
                            }
                        }
                    }
                    app.cancel_inline_edit();
                    app.dirty = false;
                }
            }
        }
        Ok(())
    }

    #[test]
    fn ribbon_actions_and_collapsed_panes_follow_the_view() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(true, true)?;
        app.perform_action(ActionId::ToggleSlideHidden);
        app.perform_action(ActionId::ToggleTheme);
        for tab in RibbonTabId::ALL {
            app.ui.active_tab = tab;
            let (text, hits) = draw(&mut app, 160, 45)?;
            assert!(text.contains("[H]") && text.contains("(Untitled)"));
            for a in actions::tab_actions(tab) {
                assert!(text.contains(a.label(true)));
                let r = hits.find_rect(|h| *h == Action(a.id)).unwrap();
                assert_eq!(hits.hit(r.x, r.y), Some(Action(a.id)));
            }
        }
        app.perform_action(ActionId::ToggleFilmstrip);
        app.perform_action(ActionId::ToggleNotesPane);
        app.ui.ribbon_collapsed = true;
        let (_, hits) = draw(&mut app, 80, 24)?;
        assert!(hits
            .find_rect(|h| matches!(h, FilmstripSlide(_) | NotesArea | RibbonTab(_)))
            .is_none());
        Ok(())
    }

    #[test]
    fn f6_keeps_selection_notes_and_live_draft() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        app.perform_action(ActionId::NewSlide);
        app.perform_action(ActionId::EditNotes);
        app.draft = "발표자 메모".into();
        app.commit_inline_edit();
        app.perform_action(ActionId::InsertTable);
        let slide = app.ui.selected_slide_id;
        let shape = app.ui.selected_shape_id.unwrap();
        app.perform_action(ActionId::ToggleTextUi);
        let (text, hits) = draw(&mut app, 80, 24)?;
        assert!(app.text_ui && text.contains("┌─") && text.contains("발표자 메모"));
        assert!(hits.find_rect(|h| *h == CanvasShape(shape)).is_some());
        app.perform_action(ActionId::ToggleTextUi);
        assert!(!app.text_ui);
        assert_eq!(app.ui.selected_slide_id, slide);
        assert_eq!(app.ui.selected_shape_id, Some(shape));
        app.perform_action(ActionId::EditNotes);
        app.editor.paste(&mut app.draft, " 초안", true);
        app.perform_action(ActionId::ToggleTextUi);
        assert!(draw(&mut app, 80, 24)?.0.contains("초안"));
        app.perform_action(ActionId::ToggleTextUi);
        assert_eq!(app.draft, "발표자 메모 초안");
        assert_eq!(app.active_notes_text(), "발표자 메모");
        assert_eq!(app.editor.caret, app.draft.len());
        assert!(matches!(
            app.ui.edit_mode,
            EditMode::InlineText { is_notes: true, .. }
        ));
        Ok(())
    }
}
