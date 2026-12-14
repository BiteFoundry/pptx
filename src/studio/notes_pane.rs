//! The notes slot can repaint a draft without building or rasterizing a slide.
use super::{
    chrome::{columns, rows, Chrome},
    EditMode, StudioFrameView, StudioHit,
};
use bitefoundry_pixel_ui::{
    DrawCtx,
    UiFontRole::{Primary, Secondary},
};
use bitefoundry_tui_chrome::Editor;
use bitefoundry_tui_mouse::{visual_row_count, wrapped_click_to_byte_offset, HitMap};
use ratatui::layout::{Margin, Rect};
use unicode_width::UnicodeWidthStr;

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
    let grip = (h * 2.).min(w / 4.);
    bar.ctx.surf.fill_rounded_rect(
        [x + (w - grip) / 2., y + h / 2. - 1.5, grip, 3.],
        1.5,
        if highlight { p.accent } else { p.subtle },
    );
    let mut labels = header.inner(Margin::new(1, 0));
    let left = columns(&mut labels, header.width.saturating_sub(8) / 2);
    bar.label(
        left,
        if ko {
            "발표자 메모"
        } else {
            "Speaker Notes"
        },
        if view.ui.notes_focused {
            p.accent
        } else {
            p.ink_soft
        },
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
    if area.is_empty() {
        return None;
    }
    bar.register(area, StudioHit::NotesArea);
    let [x, y, w, h] = bar.px(area);
    if editing || view.ui.notes_focused {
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
    let edge = |row, col| wrapped_click_to_byte_offset(text, field.width, row, col, 0);
    let at = if editing {
        text.floor_char_boundary(view.editor.caret)
    } else {
        0
    };
    let n = visual_row_count(&text[..at], field.width).saturating_sub(1);
    let current = n + usize::from(at < text.len() && edge(n + 1, 0) == at);
    let first = (current + 1).saturating_sub(field.height.into());
    let mut cursor = None;
    let mut editor = Editor::default();
    for dy in 0..field.height {
        let row = first + usize::from(dy);
        let (start, end) = (edge(row, 0), edge(row, field.width));
        let line = Rect::new(field.x, field.y + dy, field.width, 1);
        bar.ctx.input_strip(
            &mut editor,
            &text[start..end],
            line,
            bar.area,
            bar.cell,
            false,
        );
        if editing && row == current {
            let prefix = &text[start..at.max(start)];
            let col = (prefix.width() as u16).min(line.width - 1);
            cursor = Some((line.x + col, line.y));
            if view.editor.composing() {
                let pre = prefix[..prefix.floor_char_boundary(prefix.len().saturating_sub(1))]
                    .width() as u16;
                let [x, y, w, h] =
                    bar.px(Rect::new(line.x + pre, line.y, col.saturating_sub(pre), 1));
                bar.ctx.surf.fill_rect([x, y + h - 2., w, 2.], p.accent);
            }
        }
        if end == text.len() {
            break;
        }
    }
    cursor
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
}
