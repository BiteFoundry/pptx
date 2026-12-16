//! The notes slot can repaint a draft without building or rasterizing a slide.
use super::{
    chrome::{columns, rows, Chrome},
    clipboard,
    input::InputOutcome,
    EditMode, StudioApp, StudioFrameView, StudioHit,
};
use bitefoundry_pixel_ui::{
    DrawCtx,
    UiFontRole::{Primary, Secondary},
};
use bitefoundry_tui_mouse::{visual_col_to_byte_offset, visual_row_count, HitMap};
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    layout::{Margin, Rect},
};
use std::ops::Range;
use unicode_width::UnicodeWidthChar;

thread_local! {
    /// The draft as it was when Ctrl+A selected all of it. Any change, or
    /// leaving the editor, drops the selection.
    static SELECT_ALL: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Whether Ctrl+A selected the whole of this notes draft.
pub fn notes_all_selected(draft: &str) -> bool {
    SELECT_ALL.with_borrow(|s| s.as_deref() == Some(draft))
}

/// The line under the caret, with its newline when there is one.
fn line_at(text: &str, caret: usize) -> Range<usize> {
    let caret = text.floor_char_boundary(caret);
    let start = text[..caret].rfind('\n').map_or(0, |i| i + 1);
    let end = text[caret..]
        .find('\n')
        .map_or(text.len(), |i| caret + i + 1);
    start..end
}

/// "12 chars · 3 words" for the notes header.
pub fn notes_counts(text: &str, ko: bool) -> String {
    let chars = text.chars().filter(|c| *c != '\n').count();
    let words = text.split_whitespace().count();
    if ko {
        format!("{chars}자 · {words}단어")
    } else {
        format!("{chars} chars · {words} words")
    }
}

/// Clipboard, select-all and line keys while speaker notes are edited inline.
/// Ctrl+Enter commits and Enter starts a new line. `None` passes the key on.
pub fn handle_notes_key(app: &mut StudioApp, k: KeyEvent) -> Option<InputOutcome> {
    use KeyCode::*;
    if !matches!(
        app.ui.edit_mode,
        EditMode::InlineText { is_notes: true, .. }
    ) {
        return None;
    }
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let all = SELECT_ALL.take().is_some_and(|s| s == app.draft);
    let selection = if all {
        0..app.draft.len()
    } else {
        line_at(&app.draft, app.editor.caret)
    };
    match k.code {
        Char('a' | 'A') if ctrl => {
            app.editor.flush();
            SELECT_ALL.set(Some(app.draft.clone()));
        }
        Char('c' | 'C') if ctrl => {
            app.editor.flush();
            if all {
                SELECT_ALL.set(Some(app.draft.clone()));
            }
            let text = app.draft[selection].to_owned();
            if let Err(e) = clipboard::copy_text(text) {
                app.toasts.error(e.to_string());
            }
        }
        Char('x' | 'X') if ctrl => {
            app.editor.flush();
            let text = app.draft[selection.clone()].to_owned();
            match clipboard::copy_text(text) {
                Ok(()) => {
                    app.editor.caret = selection.start;
                    app.draft.replace_range(selection, "");
                }
                Err(e) => app.toasts.error(e.to_string()),
            }
        }
        Char('v' | 'V') if ctrl => {
            let text = clipboard::paste_text();
            if all {
                app.editor.flush();
                app.draft.clear();
                app.editor.caret = 0;
            }
            app.editor.paste(&mut app.draft, &text, true);
        }
        Enter if ctrl => {
            app.commit_inline_edit();
            return Some(InputOutcome::Base);
        }
        Enter if !k.modifiers.intersects(KeyModifiers::ALT) => {
            if all {
                app.editor.flush();
                app.draft.clear();
                app.editor.caret = 0;
            }
            app.editor.paste(&mut app.draft, "\n", true);
        }
        Char(_) | Backspace | Delete if all && !ctrl => {
            app.editor.flush();
            app.draft.clear();
            app.editor.caret = 0;
            if !matches!(k.code, Char(_)) {
                return Some(InputOutcome::NotesOnly);
            }
            // The typed letter goes into the emptied draft through the usual path.
            return None;
        }
        _ => return None,
    }
    Some(InputOutcome::NotesOnly)
}

pub fn paint_notes(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) -> Option<(u16, u16)> {
    let mut area = view.layout.notes;
    if area.is_empty() {
        return None;
    }
    let editing = matches!(
        view.ui.edit_mode,
        EditMode::InlineText { is_notes: true, .. }
    );
    let p = view.palette;
    let ko = view.ui.ko;
    ctx.surf.clear(p.chrome_bg);
    let mut bar = Chrome::new(view, area, ctx, hits);
    let header = rows(&mut area, 1);
    bar.register(header, StudioHit::NotesDivider);
    let [x, y, w, h] = bar.px(header);
    bar.ctx.surf.fill_rect([x, y, w, h], p.chrome_bar);
    let highlight = view.ui.notes_drag.is_some() || bar.hover == Some(StudioHit::NotesDivider);
    bar.ctx
        .surf
        .fill_rect([x, y, w, 1.], if highlight { p.accent } else { p.border });
    let mut labels = header.inner(Margin::new(1, 0));
    if editing {
        let save = columns(&mut labels, 8);
        bar.register(save, StudioHit::NotesSave);
        bar.pill(save, p.accent);
        bar.center(
            save,
            if ko { "저장" } else { "Save" },
            p.chrome_bg,
            Secondary,
        );
        let counts = notes_counts(view.draft, ko);
        if labels.width >= 60 {
            let width = (counts.chars().count() as u16 + 2).min(labels.width / 3);
            let right = Rect::new(labels.right() - width, labels.y, width, 1);
            labels.width -= width;
            bar.center(right, &counts, p.muted, Secondary);
        }
        let hint = if ko {
            "Ctrl+Enter 저장 · Enter 줄바꿈 · Esc 취소"
        } else {
            "Ctrl+Enter Save · Enter New line · Esc Cancel"
        };
        bar.center(labels, hint, p.ink_soft, Secondary);
    } else {
        let grip = (h * 2.).min(w / 4.);
        bar.ctx.surf.fill_rounded_rect(
            [x + (w - grip) / 2., y + h / 2. - 1.5, grip, 3.],
            1.5,
            if highlight { p.accent } else { p.subtle },
        );
        let left = columns(&mut labels, header.width.saturating_sub(8) / 2);
        bar.label(
            left,
            if ko {
                "발표자 메모"
            } else {
                "Speaker Notes"
            },
            p.ink_soft,
            Secondary,
        );
        if header.width >= 56 {
            let hint = if ko {
                "클릭 또는 Ctrl+Shift+N"
            } else {
                "Click or Ctrl+Shift+N"
            };
            bar.center(
                Rect::new(header.right() - 26, header.y, 26, 1),
                hint,
                p.muted,
                Secondary,
            );
        }
    }
    if area.is_empty() {
        return None;
    }
    bar.register(area, StudioHit::NotesArea);
    let [x, y, w, h] = bar.px(area);
    if editing {
        bar.ctx
            .surf
            .stroke_rounded_rect([x + 1., y + 1., w - 2., h - 2.], 3., 2., p.accent);
    }
    let field = area.inner(Margin::new(u16::from(area.width > 3), 0));
    let text = if editing {
        view.draft
    } else {
        &view.active_notes
    };
    if !editing {
        SELECT_ALL.set(None);
    } else if notes_all_selected(text) && !text.is_empty() {
        let [x, y, w, h] = bar.px(field);
        bar.ctx.surf.fill_rect([x, y, w, h], p.accent_soft);
    }
    if !editing && text.is_empty() {
        bar.label(
            Rect { height: 1, ..field },
            if ko {
                "메모를 추가하세요"
            } else {
                "Add speaker notes"
            },
            p.muted,
            Primary,
        );
        return None;
    }

    // Use the same wrap boundaries as Editor::click, including wide characters.
    let rows = wrapped_rows(text, field.width);
    let edge = |row, col| row_edge(text, &rows, row, col);
    let at = if editing {
        text.floor_char_boundary(view.editor.caret)
    } else {
        0
    };
    let n = visual_row_count(&text[..at], field.width).saturating_sub(1);
    let current = n + usize::from(at < text.len() && edge(n + 1, 0) == at);
    let first = if editing {
        (current + 1).saturating_sub(field.height.into())
    } else {
        view.ui.notes_scroll
    };
    let mut cursor = None;
    for dy in 0..field.height {
        let row = first + usize::from(dy);
        let (start, end) = (edge(row, 0), edge(row, field.width));
        let line = Rect::new(field.x, field.y + dy, field.width, 1);
        if editing && row == current {
            cursor = bar.input(view, line, &text[start..end], at.saturating_sub(start));
        } else {
            bar.label(line, &text[start..end], p.ink, Primary);
        }
        if end == text.len() {
            break;
        }
    }
    cursor
}

/// Every soft-wrapped row's byte range in one pass, split exactly like
/// `bitefoundry_tui_mouse::wrapped_click_to_byte_offset` (`\n`, a trailing
/// `\r`, wide and zero-width characters).
fn wrapped_rows(text: &str, width: u16) -> Vec<(usize, usize)> {
    let (mut rows, mut start) = (vec![], 0);
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let (mut row, mut row_w) = (start, 0u16);
        for (i, ch) in line.char_indices() {
            let w = ch.width().unwrap_or(0) as u16;
            if w > 0 && row_w > 0 && row_w.saturating_add(w) > width {
                rows.push((row, start + i));
                (row, row_w) = (start + i, w);
            } else {
                row_w = row_w.saturating_add(w);
            }
        }
        rows.push((row, start + line.len()));
        start += raw.len() + 1;
    }
    rows
}

/// `wrapped_click_to_byte_offset(text, width, row, col, 0)` over precomputed rows.
fn row_edge(text: &str, rows: &[(usize, usize)], row: usize, col: u16) -> usize {
    rows.get(row).map_or(text.len(), |&(s, e)| {
        s + visual_col_to_byte_offset(&text[s..e], col)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio::{
        chrome::tests::{draw, AREA},
        ActionId, StudioApp, StudioFonts, StudioLayout,
    };

    #[test]
    fn caret_follows_wide_soft_wraps_and_newlines_without_editing_the_deck() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(true, false)?;
        let mut fonts = StudioFonts::default();
        app.perform_action(ActionId::EditNotes);
        app.layout = StudioLayout::compute(AREA, &app.ui);
        let notes = app.layout.notes;
        let mut cursor = |app: &StudioApp| {
            let view = app.frame_view();
            let mut pos = None;
            draw(&view, &mut fonts, notes, |ctx, h| {
                pos = paint_notes(&view, ctx, h)
            });
            pos
        };
        app.draft = "가".repeat(usize::from((notes.width - 2) / 2));
        app.editor.caret = app.draft.len();
        app.draft.push('나');
        assert_eq!(cursor(&app), Some((notes.x + 1, notes.y + 2)));
        app.draft.push_str("\n셋\n넷\n다섯\n여섯");
        app.editor.caret = app.draft.len();
        assert_eq!(cursor(&app), Some((notes.x + 5, notes.bottom() - 1)));
        assert_eq!(app.deck_epoch, 0);
        assert!(app.active_notes_text().is_empty());
        app.commit_inline_edit();
        assert_eq!(cursor(&app), None);
        assert!(app.active_notes_text().ends_with("여섯"));
        Ok(())
    }

    #[test]
    fn single_pass_rows_match_wrapped_click_offsets() {
        use bitefoundry_tui_mouse::wrapped_click_to_byte_offset;
        let texts = [
            "",
            "hello world, speaker notes",
            "가나다라마바사아자차카",
            "a한b漢字c\n\n둘째 줄\r\nthird",
            "trailing\n",
            "abcd",
            "ab가\u{0301}cd\n\u{0301}e\u{200B}f",
        ];
        for text in texts {
            for width in 1..=6 {
                let rows = wrapped_rows(text, width);
                assert_eq!(
                    rows.len(),
                    visual_row_count(text, width),
                    "{text:?} @ {width}"
                );
                for row in 0..rows.len() + 2 {
                    for col in 0..=width + 1 {
                        assert_eq!(
                            row_edge(text, &rows, row, col),
                            wrapped_click_to_byte_offset(text, width, row, col, 0),
                            "{text:?} @ {width}: row {row} col {col}"
                        );
                    }
                }
            }
        }
    }
}
