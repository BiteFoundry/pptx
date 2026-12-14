//! Translate terminal events into Studio actions and the smallest necessary repaint.
use super::{actions, slideshow, ActionId, EditMode, StudioApp, StudioHit};
use bitefoundry_pptx::PptxEdit;
use bitefoundry_tui_chrome::{is_actionable_key, PaletteOutcome};
use bitefoundry_tui_mouse::{
    DragDropOutcome, DragDropState, DropFeedback, DropPosition, PaneDividerDrag,
};
use ratatui::{
    crossterm::event::{
        Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    },
    layout::{Margin, Position, Rect},
};
use tiny_skia::{Point, Transform};

/// Coalescing a burst keeps the strongest outstanding repaint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum InputOutcome {
    Ignored,
    Overlay,
    NotesOnly,
    Base,
}

use InputOutcome::*;

pub fn handle_event(app: &mut StudioApp, ev: Event, area: Rect) -> InputOutcome {
    if matches!(ev, Event::Resize(..) | Event::FocusLost) {
        app.ui.notes_drag = None;
        app.ui.drag_reorder = None;
        app.ui.hover = None;
        app.clicks.reset();
        if matches!(ev, Event::Resize(..)) {
            app.hits.clear();
        }
        return Base;
    }
    if let Event::Key(k) = ev {
        if !is_actionable_key(k) {
            return Ignored;
        }
        if k.code == KeyCode::F(5)
            && app.ui.slideshow.is_none()
            && matches!(app.ui.edit_mode, EditMode::InlineText { .. })
        {
            app.start_slideshow(k.modifiers.contains(KeyModifiers::SHIFT));
            return Base;
        }
        if k.code == KeyCode::F(6) {
            app.exit_slideshow();
            app.perform_action(ActionId::ToggleTextUi);
            return Base;
        }
    }
    if app.ui.slideshow.is_some() {
        use slideshow::SlideshowOutcome as Show;
        let result = match ev {
            Event::Key(k) => slideshow::handle_slideshow_key(app, k),
            Event::Mouse(m) => slideshow::handle_slideshow_mouse(app, m, area),
            _ => return Ignored,
        };
        return match result {
            Show::RedrawOverlay => Overlay,
            Show::RedrawBase | Show::Exited => Base,
            _ => Ignored,
        };
    }
    if let Some(outcome) = super::export_dialog::handle_event(app, &ev)
        .or_else(|| match app.right_drawer.as_ref().map(|d| d.kind) {
            Some(super::DrawerKind::Format) => super::format_drawer::handle_event(app, &ev),
            _ => super::review_drawer::handle_event(app, &ev),
        })
        .or_else(|| super::canvas_edit::handle_event(app, &ev))
    {
        return outcome;
    }
    match ev {
        Event::Mouse(m) => mouse(app, m),
        Event::Key(k) => key(app, k),
        Event::Paste(s) => match &mut app.ui.edit_mode {
            EditMode::Palette(state) => {
                state.handle_paste(&s);
                Base
            }
            EditMode::InlineText { .. }
            | EditMode::OpenPath
            | EditMode::SaveAs
            | EditMode::InsertPicturePath
            | EditMode::InsertLinkUrl => {
                let multiline = matches!(app.ui.edit_mode, EditMode::InlineText { .. });
                app.editor.paste(&mut app.draft, &s, multiline);
                draft_damage(app)
            }
            _ => Ignored,
        },
        _ => Ignored,
    }
}

fn draft_damage(app: &StudioApp) -> InputOutcome {
    if matches!(
        app.ui.edit_mode,
        EditMode::InlineText { is_notes: true, .. }
    ) {
        NotesOnly
    } else {
        Base
    }
}

fn key(app: &mut StudioApp, k: KeyEvent) -> InputOutcome {
    use KeyCode::*;
    match &mut app.ui.edit_mode {
        EditMode::Normal => return shortcut(app, k),
        EditMode::Palette(state) => match state.handle_key(k) {
            PaletteOutcome::Selected(i) => app.perform_action(actions::ACTIONS[i].id),
            PaletteOutcome::Closed => app.cancel_inline_edit(),
            PaletteOutcome::Handled => {}
        },
        EditMode::Confirm(_) => match k.code {
            Enter | Char('y' | 'Y') => app.confirm_action(true),
            Esc | Char('n' | 'N') => app.confirm_action(false),
            _ => return Ignored,
        },
        EditMode::Export(_) => return super::export_dialog::key(app, k),
        EditMode::Help => match k.code {
            Esc | F(1) | Char('q' | 'Q') => app.cancel_inline_edit(),
            _ => return Ignored,
        },
        EditMode::InlineText { .. }
        | EditMode::OpenPath
        | EditMode::SaveAs
        | EditMode::InsertPicturePath
        | EditMode::InsertLinkUrl => {
            let inline = matches!(app.ui.edit_mode, EditMode::InlineText { .. });
            let damage = draft_damage(app);
            match k.code {
                Esc => app.cancel_inline_edit(),
                Enter if damage == NotesOnly && !k.modifiers.contains(KeyModifiers::CONTROL) => {
                    app.editor.paste(&mut app.draft, "\n", true);
                    return damage;
                }
                Enter => app.commit_inline_edit(),
                Up | Down if inline => {
                    app.editor.vertical(&app.draft, k.code == Down);
                    return damage;
                }
                F(8) => app.perform_action(ActionId::ToggleLang),
                _ => {
                    app.editor.edit(&mut app.draft, k, inline);
                    return damage;
                }
            }
        }
    }
    Base
}

fn shortcut(app: &mut StudioApp, k: KeyEvent) -> InputOutcome {
    use ActionId::*;
    use KeyCode::*;
    let shift = k.modifiers.contains(KeyModifiers::SHIFT);
    let action = if k.modifiers.contains(KeyModifiers::CONTROL) {
        match k.code {
            Char('s' | 'S') if shift => SaveAs,
            Char('s' | 'S') => Save,
            Char('o' | 'O') => OpenDeck,
            Char('z' | 'Z') if shift => Redo,
            Char('z' | 'Z') => Undo,
            Char('y' | 'Y') => Redo,
            Char('m' | 'M') => NewSlide,
            Char('d' | 'D') => DuplicateSlide,
            Char('n' | 'N') if shift => EditNotes,
            Char('n' | 'N') => NewDeck,
            Char('p' | 'P') if shift => OpenPalette,
            Char('k' | 'K') => OpenPalette,
            Char('p' | 'P') => PrintDeck,
            Char('c' | 'C') => Copy,
            Char('x' | 'X') => Cut,
            Char('v' | 'V') => Paste,
            Char('g' | 'G') if shift => UngroupShapes,
            Char('g' | 'G') => GroupShapes,
            Char('=' | '+') => ZoomIn,
            Char('-') => ZoomOut,
            Char('0') => ZoomFit,
            Char('q' | 'Q') => Quit,
            _ => return Ignored,
        }
    } else {
        match k.code {
            F(1) => OpenHelp,
            F(2) if shift => EditNotes,
            Enter | F(2) => {
                edit_selected(app);
                return Base;
            }
            F(5) if shift => PlayFromCurrent,
            F(5) => PlayFromStart,
            F(8) => ToggleLang,
            F(12) => SaveAs,
            Delete => DeleteSlide,
            Char('h' | 'H') => TogglePresenterHud,
            Up if k.modifiers.contains(KeyModifiers::ALT) => MoveSlideUp,
            Down if k.modifiers.contains(KeyModifiers::ALT) => MoveSlideDown,
            Up | PageUp | Down | PageDown => {
                let i = app.current_slide_index();
                let next = if matches!(k.code, Up | PageUp) {
                    i.saturating_sub(1)
                } else {
                    i + 1
                };
                app.select_slide_by_index(next);
                return Base;
            }
            Esc => {
                app.ui.selected_shape_id = None;
                app.manip = Default::default();
                app.ui.drag_reorder = None;
                app.ui.notes_drag = None;
                return Base;
            }
            _ => return Ignored,
        }
    };
    app.perform_action(action);
    Base
}

fn edit_selected(app: &mut StudioApp) {
    if app.ui.selected_shape_id.is_some() {
        if let Err(e) = app.begin_inline(app.ui.selected_slide_id, ActionId::InsertTextBox) {
            app.toasts.error(e.to_string());
        }
    } else {
        app.perform_action(ActionId::EditTitle);
    }
}

fn shape_at(app: &mut StudioApp, pos: Position) -> Option<u32> {
    let (w, h) = app.ui.last_cell_px;
    let pixel = [
        (pos.x as f32 + 0.5) * w as f32,
        (pos.y as f32 + 0.5) * h as f32,
    ];
    app.viewport.px_to_norm(pixel)?;
    let [x, y] = app.viewport.px_to_pt(pixel);
    let scene = app.ensure_scene(app.ui.selected_slide_id).ok()?;
    scene.hit_bounds.iter().rev().find_map(|b| {
        let [a, bx, c, d, tx, ty] = b.transform;
        let mut point = Point::from_xy(x, y);
        Transform::from_row(a, bx, c, d, tx, ty)
            .invert()?
            .map_point(&mut point);
        let [left, top, w, h] = b.local_rect_pt;
        ((left..=left + w).contains(&point.x) && (top..=top + h).contains(&point.y))
            .then_some(b.shape_id)
    })
}

fn mouse(app: &mut StudioApp, m: MouseEvent) -> InputOutcome {
    use MouseButton::Left;
    use MouseEventKind::*;
    use StudioHit::*;
    let pos = Position::new(m.column, m.row);
    let hit = app.hits.hit(pos.x, pos.y);
    if m.kind == Moved {
        if app.ui.hover == hit || matches!(app.ui.edit_mode, EditMode::InlineText { .. }) {
            return Ignored;
        }
        app.ui.hover = hit;
        return Base;
    }
    if matches!(m.kind, Drag(Left) | Up(Left)) {
        return drag(app, pos, hit, m.kind == Up(Left));
    }
    if matches!(m.kind, ScrollUp | ScrollDown) && matches!(app.ui.edit_mode, EditMode::Normal) {
        let scroll = &mut app.ui.filmstrip_scroll;
        *scroll = if m.kind == ScrollUp {
            scroll.saturating_sub(1)
        } else {
            (*scroll + 1).min(app.session.deck().slides().len().saturating_sub(1))
        };
        return Base;
    }
    let (Down(Left), Some(hit)) = (m.kind, hit) else {
        return Ignored;
    };
    let double = app.clicks.record(pos).is_double();
    if !matches!(app.ui.edit_mode, EditMode::Normal) {
        match hit {
            ModalItem(i) if matches!(app.ui.edit_mode, EditMode::Palette(_) | EditMode::Help) => {
                app.cancel_inline_edit();
                app.perform_action(actions::ACTIONS[i].id);
            }
            ModalConfirm(yes) => app.confirm_action(yes),
            ModalBackdrop => app.cancel_inline_edit(),
            NotesArea if draft_damage(app) == NotesOnly => {
                let mut field = app.hits.find_rect(|h| *h == NotesArea).unwrap();
                if !app.text_ui && field.width > 3 {
                    field = field.inner(Margin::new(1, 0));
                }
                app.editor.click(&app.draft, field, pos.x, pos.y, true);
                return NotesOnly;
            }
            _ => return Ignored,
        }
        return Base;
    }
    match hit {
        RibbonTab(tab) => app.ui.active_tab = tab,
        Action(id) => app.perform_action(id),
        FilmstripToggle => app.perform_action(ActionId::ToggleFilmstrip),
        FilmstripSlide(id) => {
            app.select_slide(id);
            let mut drag = DragDropState::new();
            drag.begin_pending(id, "", pos);
            app.ui.drag_reorder = Some(drag);
        }
        NotesDivider => {
            let mut divider = PaneDividerDrag::new();
            divider.start(0, pos.y, app.ui.notes_rows);
            app.ui.notes_drag = Some(divider);
        }
        NotesArea => app.perform_action(ActionId::EditNotes),
        CanvasShape(_) | CanvasStage => {
            let id = match hit {
                CanvasShape(id) => Some(id),
                _ if app.text_ui => None,
                _ => shape_at(app, pos),
            };
            let edit = double && id.is_some() && id == app.ui.selected_shape_id;
            app.ui.selected_shape_id = id;
            app.manip.selected_ids = id.into_iter().collect();
            if edit {
                edit_selected(app);
            }
        }
        StatusPlay => app.perform_action(ActionId::PlayFromStart),
        StatusZoomOut => app.perform_action(ActionId::ZoomOut),
        StatusZoomIn => app.perform_action(ActionId::ZoomIn),
        StatusZoomFit => app.perform_action(ActionId::ZoomFit),
        StatusLang => app.perform_action(ActionId::ToggleLang),
        StatusTheme => app.perform_action(ActionId::ToggleTheme),
        ModalItem(_) | ModalConfirm(_) | ModalBackdrop | ModalCard | ModalInput
        | RibbonOverflow | PopoverItem(_) | Placeholder(_) | TableCell(..) | ContextMenuItem(_)
        | NotesSave | StatusLayout | FormatField(_) => return Ignored,
    }
    Base
}

fn drag(app: &mut StudioApp, pos: Position, hit: Option<StudioHit>, release: bool) -> InputOutcome {
    if let Some(divider) = &mut app.ui.notes_drag {
        let max = app.layout.left.height.saturating_sub(4);
        if let Some(rows) = divider.update_reversed(pos.y, 2, max) {
            app.ui.notes_rows = rows;
        }
        if release {
            app.ui.notes_drag = None;
        }
        return Base;
    }
    let from = app.current_slide_index();
    let Some(drag) = &mut app.ui.drag_reorder else {
        return Ignored;
    };
    let slides = app.session.deck().slides();
    drag.on_drag(pos);
    drag.set_feedback(hit.and_then(|hit| {
        let StudioHit::FilmstripSlide(id) = hit else {
            return None;
        };
        let index = slides.iter().position(|s| s.slide_id == id)?;
        let rect = app.hits.find_rect(|h| *h == hit)?;
        let target = if index > from {
            DropPosition::After(id)
        } else {
            DropPosition::Before(id)
        };
        Some(DropFeedback::valid(target, rect, ""))
    }));
    if release {
        let outcome = drag.on_up(pos);
        app.ui.drag_reorder = None;
        if let DragDropOutcome::Dropped {
            payload: slide_id,
            target,
        } = outcome
        {
            if let Some(index) = slides
                .iter()
                .position(|s| s.slide_id == *target.target())
                .filter(|&i| i != from)
            {
                if let Err(e) =
                    app.apply_deck_edits(&[PptxEdit::ReorderSlide { slide_id, index }], None)
                {
                    app.toasts.error(e.to_string());
                }
            }
        }
    }
    Base
}
