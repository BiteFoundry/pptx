//! Translate terminal events into Studio actions and the smallest necessary repaint.
use super::{
    actions, clipboard,
    dialogs::{self, DialogOutcome},
    selection_pane, slideshow, theme_prefs, ActionId, DirtySlots, DrawerKind, EditMode,
    FormatPainterMode, RibbonPopover, RibbonTabId, StudioApp, StudioHit, ViewMode,
};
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
    let moved = matches!(ev, Event::Mouse(m) if m.kind == MouseEventKind::Moved);
    let selection = (app.ui.selected_slide_id, app.ui.selected_shape_id);
    let outcome = route(app, ev, area);
    // Hovering keeps the selection, and with it the contextual tabs.
    let same = selection == (app.ui.selected_slide_id, app.ui.selected_shape_id);
    if outcome != Ignored && !(moved && same) {
        app.sync_focus_context();
    }
    if outcome == NotesOnly {
        app.mark_dirty_preserve_hits(DirtySlots::NOTES);
    }
    outcome
}

/// The slot that paints `hit` and its hover state.
fn hit_slot(app: &StudioApp, hit: StudioHit) -> DirtySlots {
    use StudioHit::*;
    let layout = &app.layout;
    let slot = match hit {
        RibbonTab(_) | RibbonOverflow | StatusBadgeReload => DirtySlots::TOP,
        FilmstripSlide(_) | FilmstripToggle | FilmstripDivider => DirtySlots::LEFT,
        CanvasStage | CanvasShape(_) | Placeholder(_) | TableCell(..) | MiniToolbarAction(_)
        | CanvasCommentPin(_) | CanvasScrollbarH | CanvasScrollbarV => DirtySlots::CANVAS,
        NotesDivider | NotesArea | NotesSave => DirtySlots::NOTES,
        StatusPlay | StatusZoomOut | StatusZoomIn | StatusZoomFit | StatusLang | StatusTheme
        | StatusLayout | StatusZoomSlider | StatusMouseCapture | StatusViewMode(_) => {
            DirtySlots::STATUS
        }
        SorterSlide(_) | SorterSection(_) | RulerH | RulerV | GuideLineH(_) | GuideLineV(_)
        | FocusExit | MediaPlay(_) | TextShapeHandle(..) | TextShapeRotate(_) => DirtySlots::CANVAS,
        SectionHeader(_) | SectionToggle(_) => DirtySlots::LEFT | DirtySlots::CANVAS,
        MasterPart(_) => DirtySlots::LEFT,
        SelectionRow(_) | SelectionEye(_) | SelectionLock(_) | SelectionRename(_)
        | SelectionMoveUp(_) | SelectionMoveDown(_) | TransitionPreset(_) | TransitionField(_)
        | TransitionApplyAll | AnimationRow(_) | AnimationAdd | AnimationEdit(_)
        | AnimationDelete(_) | AnimationUp(_) | AnimationDown(_) => DirtySlots::RIGHT_DRAWER,
        ThemePickerRow(_) | ThemePickerBackdrop | PresenterTimerToggle | PresenterTimerReset
        | PresenterGridCell(_) => DirtySlots::OVERLAY,
        RightDrawerDivider | FormatField(_) | FormatToggle(_) | AuditQuickFix(_)
        | CommentEdit(_) | CommentFilterToggle | CommentScopeToggle | CommentAuthorEdit
        | FileBrowserEntry(_) | FileBrowserUp | FileRecent(_) => DirtySlots::RIGHT_DRAWER,
        FindInput | ReplaceInput | FindPrev | FindNext | FindReplaceOne | FindReplaceAll
        | FindToggleCase | FindToggleWord | FindClose => DirtySlots::FIND,
        ModalItem(_) | ModalConfirm(_) | ModalBackdrop | ModalCard | ModalInput
        | PopoverItem(_) | ContextMenuItem(_) | PopoverSearchInput | PopoverTab(_)
        | TableGridCell(..) | DialogField(_) | DialogGridCell(..) | DialogButton(_) => {
            DirtySlots::OVERLAY
        }
        // Commands sit in the ribbon, rail, status bar, drawers and overlays.
        Action(_) => {
            let regions = [
                (
                    layout.filmstrip_overlay.unwrap_or_default(),
                    DirtySlots::OVERLAY,
                ),
                (
                    layout.right_drawer_overlay.unwrap_or_default(),
                    DirtySlots::OVERLAY,
                ),
                (layout.top, DirtySlots::TOP),
                (layout.status, DirtySlots::STATUS),
                (layout.left, DirtySlots::LEFT),
                (layout.right_drawer, DirtySlots::RIGHT_DRAWER),
                (layout.find_bar, DirtySlots::FIND),
                (layout.canvas, DirtySlots::CANVAS),
            ];
            let mut slots = DirtySlots::NONE;
            for (r, _) in app.hits.entries().iter().filter(|(_, h)| *h == hit) {
                let found = regions
                    .iter()
                    .find(|(o, _)| o.contains(Position::new(r.x, r.y)));
                slots |= found.map_or(DirtySlots::BASE, |&(_, slot)| slot);
            }
            return slots;
        }
    };
    match slot {
        DirtySlots::LEFT if layout.filmstrip_overlay.is_some() => DirtySlots::OVERLAY,
        DirtySlots::RIGHT_DRAWER if layout.right_drawer_overlay.is_some() => DirtySlots::OVERLAY,
        slot => slot,
    }
}

/// Slots to repaint when the hover moves from `prev` to `next`, including the
/// status bar tooltip unless a toast covers it.
fn hover_slots(app: &StudioApp, prev: Option<StudioHit>, next: Option<StudioHit>) -> DirtySlots {
    let mut slots = DirtySlots::NONE;
    for hit in [prev, next].into_iter().flatten() {
        slots |= hit_slot(app, hit);
    }
    let (ko, s) = (app.ui.ko, &app.session);
    let tip = |hit| super::chrome::tooltip_for_hit(hit, ko, s.undo_label(), s.redo_label());
    if app.toasts.current().is_none() && tip(prev) != tip(next) {
        slots |= DirtySlots::STATUS;
    }
    slots
}

fn route(app: &mut StudioApp, ev: Event, area: Rect) -> InputOutcome {
    if matches!(ev, Event::Resize(..) | Event::FocusLost) {
        app.ui.filmstrip_drag = None;
        app.ui.drawer_drag = None;
        app.manip.drag = None;
        app.manip.previews.clear();
        app.manip.snap_guides.clear();
        app.manip.live_angle_deg = None;
        app.ui.notes_drag = None;
        app.ui.drag_reorder = None;
        app.zoom_drag = false;
        app.ui.hover = None;
        app.clicks.reset();
        if matches!(ev, Event::Resize(..)) {
            app.ui.compact_filmstrip_open = false;
            app.hits.clear();
        }
        return Base;
    }
    if matches!(ev, Event::FocusGained) {
        app.mark_active();
    }
    if let Event::Key(k) = ev {
        if !is_actionable_key(k) {
            return Ignored;
        }
        if banner_key(app, k) {
            return Base;
        }
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        // Shift+Space switches the Hangul IME only, before any editor sees the space.
        if k.code == KeyCode::Char(' ')
            && shift
            && !k
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            && app.ui.slideshow.is_none()
        {
            app.toggle_ime();
            return draft_damage(app);
        }
        if app.ui.keytips_open {
            if keytip(app, k) {
                return Base;
            }
            app.mark_dirty(DirtySlots::TOP);
        }
        if let Some(RibbonPopover::TableGridPicker { hover: (r, c) }) = app.ui.active_popover {
            // Arrows size the table, Enter inserts it.
            let (rows, cols) = super::popovers::GRID;
            let hover = match k.code {
                KeyCode::Up => Some((r.saturating_sub(1), c)),
                KeyCode::Down => Some(((r + 1).min(rows - 1), c)),
                KeyCode::Left => Some((r, c.saturating_sub(1))),
                KeyCode::Right => Some((r, (c + 1).min(cols - 1))),
                KeyCode::Enter => {
                    insert_table_grid(app, r, c);
                    None
                }
                _ => None,
            };
            app.ui.active_popover = hover.map(|hover| RibbonPopover::TableGridPicker { hover });
            if hover.is_some() {
                app.mark_dirty(DirtySlots::OVERLAY);
            }
            if !matches!(k.code, KeyCode::F(5 | 6)) {
                return Base;
            }
        }
        if app.ui.active_popover.is_some() {
            let cols = app.ui.popover_cols.max(1);
            match k.code {
                KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right
                    if cols > 1 || matches!(k.code, KeyCode::Up | KeyCode::Down) =>
                {
                    let slots = DirtySlots::OVERLAY | hover_slots(app, app.ui.hover, None);
                    app.mark_dirty(slots);
                    app.ui.hover = None;
                    let last = app.menu_items().len().saturating_sub(1);
                    let delta = match k.code {
                        KeyCode::Up => -(cols as isize),
                        KeyCode::Down => cols as isize,
                        KeyCode::Left => -1,
                        _ => 1,
                    };
                    app.ui.popover_selected = app
                        .ui
                        .popover_selected
                        .saturating_add_signed(delta)
                        .min(last);
                }
                KeyCode::Enter => activate_item(app, app.ui.popover_selected),
                // Typing filters the font list instead of closing it.
                _ if super::chrome::handle_popover_search_key(app, k) => {}
                _ => app.ui.active_popover = None,
            }
            if !matches!(k.code, KeyCode::F(5 | 6)) {
                return Base;
            }
        }
        let editing = matches!(app.ui.edit_mode, EditMode::InlineText { .. })
            || app.manip.text_draft.is_some();
        if k.code == KeyCode::F(5) && app.ui.slideshow.is_none() {
            let files = app
                .right_drawer
                .as_ref()
                .is_some_and(|d| d.kind == DrawerKind::Files);
            if app.drawer_focus && files && !shift && matches!(app.ui.edit_mode, EditMode::Normal) {
                app.index_files();
                return Base;
            }
            // Play only what was committed. A failed commit keeps the editor open.
            if editing {
                if app.commit_active_edit() {
                    app.start_slideshow(shift);
                }
                return Base;
            }
        }
        if ctrl
            && matches!(k.code, KeyCode::Char('f' | 'F' | 'h' | 'H'))
            && app.ui.slideshow.is_none()
            && (editing || matches!(app.ui.edit_mode, EditMode::Normal))
        {
            if editing && !app.commit_active_edit() {
                return Base;
            }
            let find = matches!(k.code, KeyCode::Char('f' | 'F'));
            app.perform_action(if find {
                ActionId::FindText
            } else {
                ActionId::ReplaceText
            });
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
    let ev = match ev {
        // Ctrl+V pastes into the focused field like the terminal does.
        Event::Key(k)
            if k.modifiers == KeyModifiers::CONTROL
                && matches!(k.code, KeyCode::Char('v' | 'V'))
                && field_focused(app) =>
        {
            let text = clipboard::text();
            if text.is_empty() {
                app.toasts.error("Clipboard is empty");
                return Base;
            }
            Event::Paste(text)
        }
        ev => ev,
    };
    if matches!(app.ui.edit_mode, EditMode::ThemePicker) {
        return match ev {
            Event::Key(k) => theme_prefs::handle_theme_picker_key(app, k),
            Event::Mouse(m) => theme_prefs::handle_theme_picker_mouse(app, m, area),
            Event::Paste(text) => theme_prefs::handle_theme_picker_paste(app, &text),
            _ => Ignored,
        };
    }
    if let EditMode::Dialog(state) = &mut app.ui.edit_mode {
        return match dialogs::handle_dialog_event(state, &mut app.editor, &ev, &app.hits) {
            DialogOutcome::Ignored => Ignored,
            DialogOutcome::Redraw => Base,
            done => {
                app.finish_dialog(done);
                Base
            }
        };
    }
    if let Some(outcome) = super::export_dialog::handle_event(app, &ev) {
        if let Event::Paste(s) = &ev {
            clipboard::text_pasted(s, false);
        }
        return outcome;
    }
    if app.ui.active_popover.is_some() {
        return match ev {
            Event::Mouse(m) => mouse(app, m),
            _ => Ignored,
        };
    }
    // Esc leaves Focus once nothing else is open.
    if matches!(ev, Event::Key(k) if k.code == KeyCode::Esc)
        && app.ui.view_mode == ViewMode::Focus
        && matches!(app.ui.edit_mode, EditMode::Normal)
        && app.manip.text_draft.is_none()
    {
        app.set_view_mode(ViewMode::Normal);
        return Base;
    }
    let inline = matches!(app.ui.edit_mode, EditMode::InlineText { .. });
    if let Event::Mouse(m) = ev {
        if inline || matches!(app.ui.edit_mode, EditMode::Normal) {
            if let Some(result) = pointer(app, m) {
                return result;
            }
        }
    }
    // The open find bar takes its clicks, and its keys and pastes while focused.
    if matches!(app.ui.edit_mode, EditMode::Normal) {
        if let Some(outcome) = super::chrome::handle_find_event(app, &ev) {
            if let Event::Paste(s) = &ev {
                clipboard::text_pasted(s, false);
            }
            return outcome;
        }
    }
    if let Event::Key(k) = ev {
        if inline && k.modifiers.contains(KeyModifiers::CONTROL) && app.inline_target.is_some() {
            if matches!(k.code, KeyCode::Char('s' | 'S')) {
                if app.commit_active_edit()
                    && (app.session.path().is_some() || k.modifiers.contains(KeyModifiers::SHIFT))
                {
                    shortcut(app, k);
                }
                return Base;
            }
            if app.manip.text_draft.is_some()
                && matches!(
                    k.code,
                    KeyCode::Char('b' | 'B' | 'i' | 'I' | 'u' | 'U' | '1' | '>' | '<' | '.' | ',')
                )
            {
                return shortcut(app, k);
            }
        }
    }
    let drawer = app.right_drawer.as_ref().map(|d| d.kind);
    let editing_canvas = !app.drawer_focus
        && matches!(app.ui.edit_mode, EditMode::Normal)
        && (matches!(ev,Event::Key(k) if k.code != KeyCode::Esc) || matches!(ev, Event::Paste(_)));
    let result = match drawer {
        Some(DrawerKind::Format) => super::format_drawer::handle_event(app, &ev),
        Some(DrawerKind::Selection) if app.drawer_focus => match ev {
            Event::Key(k) => Some(selection_pane::handle_key(app, k)).filter(|o| *o != Ignored),
            _ => None,
        },
        Some(_) if editing_canvas => None,
        _ => super::review_drawer::handle_event(app, &ev),
    };
    if let Some(outcome) = result.or_else(|| super::canvas_edit::handle_event(app, &ev)) {
        return outcome;
    }
    match ev {
        Event::Mouse(m) => mouse(app, m),
        Event::Key(k) => key(app, k),
        Event::Paste(s) => match &mut app.ui.edit_mode {
            EditMode::Palette(state) => {
                app.editor.paste(&mut state.query, &s, false);
                clipboard::text_pasted(&s, false);
                state.selected = 0;
                Base
            }
            EditMode::InlineText { .. }
            | EditMode::OpenPath
            | EditMode::SaveAs
            | EditMode::InsertPicturePath
            | EditMode::InsertLinkUrl => {
                let multiline = matches!(app.ui.edit_mode, EditMode::InlineText { .. });
                app.editor.paste(&mut app.draft, &s, multiline);
                clipboard::text_pasted(&s, multiline);
                draft_damage(app)
            }
            _ => Ignored,
        },
        _ => Ignored,
    }
}

/// The comment or search field of a drawer has the keyboard.
fn drawer_typing(app: &StudioApp) -> bool {
    app.drawer_focus
        && (app.right_drawer.as_ref())
            .is_some_and(|d| matches!(d.kind, DrawerKind::Review | DrawerKind::Files))
}

/// A text field has the keyboard. The notes and shape text editors read the clipboard themselves.
fn field_focused(app: &StudioApp) -> bool {
    match &app.ui.edit_mode {
        EditMode::Normal => (app.ui.find.open && app.ui.find.focused) || drawer_typing(app),
        EditMode::InlineText {
            shape_id, is_notes, ..
        } => !is_notes && (shape_id.is_none() || app.inline_target.is_none()),
        EditMode::Confirm(_) | EditMode::Help => false,
        _ => true,
    }
}

/// R and K answer the changed-on-disk banner, unless something else takes the key.
fn banner_key(app: &mut StudioApp, k: KeyEvent) -> bool {
    // An empty comment or search field takes its first letter.
    let typing = drawer_typing(app);
    let command = (k.modifiers).intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    if !app.external_changed || typing || command || app.has_active_interaction() {
        return false;
    }
    match k.code {
        KeyCode::Char('r' | 'R') => app.perform_action(ActionId::ReloadDeck),
        KeyCode::Char('k' | 'K') => app.keep_my_edits(),
        _ => return false,
    }
    true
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
    if let Some(outcome) = super::notes_pane::handle_notes_key(app, k) {
        return outcome;
    }
    match &mut app.ui.edit_mode {
        EditMode::Normal => return shortcut(app, k),
        EditMode::Palette(state)
            if matches!(
                k.code,
                Left | Right | Home | End | Delete | Backspace | Char(_)
            ) && !k
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            app.editor.edit(&mut state.query, k, true);
            state.selected = 0;
        }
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
        // Routed to the dialog and the theme picker before this point.
        EditMode::Dialog(_) | EditMode::ThemePicker => return Ignored,
        EditMode::Help => match k.code {
            Esc | F(1) | Char('q' | 'Q') => app.cancel_inline_edit(),
            Up | Down | PageUp | PageDown => {
                let rows = app
                    .hits
                    .entries()
                    .iter()
                    .rev()
                    .take_while(|(_, h)| matches!(h, StudioHit::ModalItem(_)))
                    .count()
                    .max(1);
                let max = actions::ACTIONS
                    .iter()
                    .filter(|a| !a.shortcut.is_empty())
                    .count()
                    .saturating_sub(rows);
                let n = if matches!(k.code, PageUp | PageDown) {
                    rows
                } else {
                    1
                };
                app.ui.help_scroll = if matches!(k.code, Up | PageUp) {
                    app.ui.help_scroll.saturating_sub(n)
                } else {
                    (app.ui.help_scroll + n).min(max)
                };
            }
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
                Enter
                    if (damage == NotesOnly
                        || k.modifiers.contains(KeyModifiers::SHIFT)
                            && app
                                .inline_target
                                .as_ref()
                                .is_some_and(|t| t.action == ActionId::EditBody))
                        && !k.modifiers.contains(KeyModifiers::CONTROL) =>
                {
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
                    app.editor.edit(&mut app.draft, k, true);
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
            F(1) => ToggleRibbonCollapse,
            Char('f' | 'F') => FindText,
            Char('h' | 'H') => ReplaceText,
            Char('a' | 'A') => SelectAll,
            // The Shift forms come first so Copy and Paste keep the plain keys.
            Char('c' | 'C') if shift => FormatPainter,
            Char('v' | 'V') if shift => PasteSpecial,
            Char('s' | 'S') if shift => SaveAs,
            Char('s' | 'S') => Save,
            Char('o' | 'O') => OpenDeck,
            Char('z' | 'Z') if shift => Redo,
            Char('z' | 'Z') => Undo,
            Char('y' | 'Y') => Redo,
            Char('m' | 'M') => NewSlide,
            Char('1') => ToggleFormatDrawer,
            Char('b' | 'B') => ToggleBold,
            Char('i' | 'I') => ToggleItalic,
            Char('u' | 'U') => ToggleUnderline,
            Char('>' | '.') if shift => FontSizeUp,
            Char('<' | ',') if shift => FontSizeDown,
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
            Enter | F(2) => EditTitle,
            F(4) => EditSizePos,
            F(5) if shift => PlayFromCurrent,
            F(5) => PlayFromStart,
            F(8) => ToggleLang,
            F(9) => ToggleKeyTips,
            F(10) if k.modifiers.contains(KeyModifiers::ALT) => ToggleSelectionPane,
            F(10) => ReloadDeck,
            F(12) => SaveAs,
            Tab | BackTab => {
                cycle_shape(app, shift || k.code == BackTab);
                return Base;
            }
            Delete => DeleteSlide,
            Char('m' | 'M') if k.modifiers.contains(KeyModifiers::ALT) => NewSlide,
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
            // Keytips, popovers, dialogs and editors take Esc before this point.
            Esc if app.ui.find.open => {
                app.ui.find.open = false;
                app.ui.find.focused = false;
                return Base;
            }
            Esc if app.ui.format_painter != FormatPainterMode::Off => {
                app.ui.format_painter = FormatPainterMode::Off;
                return Base;
            }
            Esc => {
                app.ui.table_cell = None;
                app.ui.table_selection = None;
                app.ui.group_edit_id = None;
                app.ui.selected_shape_id = None;
                app.manip = Default::default();
                app.ui.drag_reorder = None;
                app.ui.notes_drag = None;
                clipboard::cancel_slide_move();
                return Base;
            }
            _ => return Ignored,
        }
    };
    app.perform_action(action);
    Base
}

// Settle the current editor before dispatching an outside press to its actual target.
fn pointer(app: &mut StudioApp, m: MouseEvent) -> Option<InputOutcome> {
    use MouseButton::{Left, Right};
    use MouseEventKind::*;
    use StudioHit::*;
    let pos = Position::new(m.column, m.row);
    let hit = app.hits.hit(pos.x, pos.y);
    let layout = app.layout;
    let drawer = layout
        .right_drawer_overlay
        .unwrap_or(layout.right_drawer)
        .contains(pos);
    if matches!(m.kind, ScrollUp | ScrollDown) {
        if drawer {
            return None;
        }
        let delta = if m.kind == ScrollDown { 1 } else { -1 };
        let count = app.session.deck().slides().len();
        if layout.left.contains(pos) || layout.filmstrip_overlay.is_some_and(|r| r.contains(pos)) {
            if app.ui.view_mode == ViewMode::SlideMaster {
                let parts = super::filmstrip::master_parts(app.session.deck()).len();
                app.ui.master_scroll = app
                    .ui
                    .master_scroll
                    .saturating_add_signed(delta)
                    .min(parts.saturating_sub(1));
            } else {
                app.ui.filmstrip_scroll = app
                    .ui
                    .filmstrip_scroll
                    .saturating_add_signed(delta)
                    .min(count.saturating_sub(1));
            }
        } else if layout.notes.contains(pos) {
            if draft_damage(app) == NotesOnly {
                app.editor.vertical(&app.draft, delta > 0);
            } else {
                let max = bitefoundry_tui_mouse::visual_row_count(
                    &app.active_notes_text(),
                    layout.notes.width.saturating_sub(2).max(1),
                )
                .saturating_sub(layout.notes.height.saturating_sub(1) as usize);
                app.ui.notes_scroll = app.ui.notes_scroll.saturating_add_signed(delta).min(max);
            }
        } else if layout.canvas.contains(pos) {
            // Ctrl zooms at the pointer; Shift or a zoomed view pans.
            if let Some(outcome) = super::canvas_edit::handle_event(app, &Event::Mouse(m)) {
                return Some(outcome);
            }
            if matches!(app.ui.edit_mode, EditMode::Normal) {
                let next = app.current_slide_index().saturating_add_signed(delta);
                if next != app.current_slide_index() {
                    app.select_slide_by_index(next);
                }
            }
        } else {
            return Some(Ignored);
        }
        return Some(Base);
    }
    if !matches!(m.kind, Down(Left | Right)) {
        return None;
    }
    if matches!(app.ui.edit_mode, EditMode::InlineText { .. }) && app.inline_target.is_some() {
        match hit {
            Some(NotesSave) => {
                app.commit_active_edit();
                return Some(Base);
            }
            Some(NotesArea) if draft_damage(app) == NotesOnly => return Some(mouse(app, m)),
            Some(ModalCard) if app.text_ui => return Some(Ignored),
            Some(ModalInput)
                if !drawer
                    || app.text_ui
                        && app
                            .hits
                            .find_rect(|h| *h == ModalCard)
                            .is_some_and(|r| r.contains(pos)) =>
            {
                return Some(mouse(app, m))
            }
            Some(FormatField(_)) if app.manip.text_draft.is_some() => return None,
            // Text commands apply to the open draft and its selection.
            Some(h)
                if app.manip.text_draft.is_some() && super::canvas_edit::keeps_draft(Some(h)) =>
            {
                return None
            }
            Some(CanvasStage | CanvasShape(_) | Placeholder(_) | TableCell(..))
                if app.manip.text_draft.is_some() =>
            {
                return None
            }
            _ => {
                if !app.commit_active_edit() {
                    return Some(Base);
                }
            }
        }
    }
    if let (Down(Left), Some(CanvasCommentPin(i))) = (m.kind, hit) {
        open_comment(app, i);
        return Some(Base);
    }
    if drawer {
        let returned = !app.drawer_focus || hit == Some(ModalInput);
        app.drawer_focus = true;
        if returned {
            super::review_drawer::refocus(app);
        }
    } else {
        app.leave_drawer();
    }
    app.ui.find.focused = matches!(
        hit,
        Some(
            FindInput
                | ReplaceInput
                | FindPrev
                | FindNext
                | FindReplaceOne
                | FindReplaceAll
                | FindToggleCase
                | FindToggleWord
        )
    );
    None
}

fn activate_item(app: &mut StudioApp, index: usize) {
    if let Err(e) = app.choose(index) {
        app.toasts.error(e.to_string());
    }
}

/// Close the table grid and insert a table of rows 0..=r and columns 0..=c.
fn insert_table_grid(app: &mut StudioApp, r: usize, c: usize) {
    app.ui.active_popover = None;
    if let Err(e) = super::popovers::table_grid_insert(app, r + 1, c + 1) {
        app.toasts.error(e.to_string());
    }
}

/// Open the Review drawer on the current slide's comment `i`, as its pin shows.
fn open_comment(app: &mut StudioApp, i: usize) {
    let deck = app.session.deck();
    let id = deck
        .comments(app.ui.selected_slide_id)
        .ok()
        .and_then(|c| c.into_iter().nth(i))
        .map(|c| c.id);
    let row = super::review_drawer::comment_rows(deck, &app.ui, app.current_slide_index())
        .ok()
        .and_then(|rows| rows.iter().position(|r| Some(&r.comment.id) == id.as_ref()));
    if app
        .right_drawer
        .as_ref()
        .is_none_or(|d| d.kind != DrawerKind::Review)
    {
        app.perform_action(ActionId::ToggleReviewDrawer);
    }
    app.ui.find.focused = false;
    if let Some(row) = row {
        app.drawer_focus = true;
        super::review_drawer::pick_row(app, row);
        return;
    }
    // A filter hides this comment. Delete must not reach the first row or an earlier shape.
    app.leave_drawer();
    super::canvas_edit::select(app, []);
    if let Some(d) = app.right_drawer.as_mut() {
        d.selected = 0;
    }
}

fn mouse(app: &mut StudioApp, m: MouseEvent) -> InputOutcome {
    use MouseButton::Left;
    use MouseEventKind::*;
    use StudioHit::*;
    let pos = Position::new(m.column, m.row);
    let hit = app.hits.hit(pos.x, pos.y);
    if m.kind == Moved {
        let mut grid = false;
        if let (Some(RibbonPopover::TableGridPicker { hover }), Some(TableGridCell(r, c))) =
            (&mut app.ui.active_popover, hit)
        {
            grid = *hover != (r, c);
            *hover = (r, c);
        }
        if grid {
            app.mark_dirty_preserve_hits(DirtySlots::OVERLAY);
        }
        if app.ui.hover == hit || matches!(app.ui.edit_mode, EditMode::InlineText { .. }) {
            return if grid { Base } else { Ignored };
        }
        let slots = hover_slots(app, app.ui.hover, hit);
        app.ui.hover = hit;
        app.mark_dirty_preserve_hits(slots);
        return Base;
    }
    if matches!(m.kind, Drag(Left) | Up(Left)) {
        return drag(app, pos, hit, m.kind == Up(Left));
    }
    let (Down(Left), Some(hit)) = (m.kind, hit) else {
        return Ignored;
    };
    if app.ui.active_popover.is_some() {
        match hit {
            PopoverItem(i) | ContextMenuItem(i) => activate_item(app, i),
            TableGridCell(r, c) => insert_table_grid(app, r, c),
            ModalCard | PopoverSearchInput => return Ignored,
            _ => app.ui.active_popover = None,
        }
        return Base;
    }
    if !matches!(app.ui.edit_mode, EditMode::Normal) {
        match hit {
            ModalItem(i) if matches!(app.ui.edit_mode, EditMode::Palette(_) | EditMode::Help) => {
                app.cancel_inline_edit();
                if let Some(action) = actions::ACTIONS.get(i) {
                    app.perform_action(action.id);
                }
            }
            ModalConfirm(yes) => app.confirm_action(yes),
            ModalCard => return Ignored,
            ModalInput => {
                let mut field = app.hits.find_rect(|h| *h == ModalInput).unwrap();
                let inline = matches!(app.ui.edit_mode, EditMode::InlineText { .. });
                if app.text_ui && inline {
                    app.editor.flush();
                    let prev = app
                        .manip
                        .text_draft
                        .as_ref()
                        .and_then(|d| d.selection)
                        .map_or(app.editor.caret, |(a, _)| a);
                    let at = app.editor.drag_offset(&app.draft, field, pos.x, pos.y);
                    app.editor.caret = app.draft.floor_char_boundary(at);
                    if let Some(d) = &mut app.manip.text_draft {
                        d.selection = m
                            .modifiers
                            .contains(KeyModifiers::SHIFT)
                            .then_some((prev, app.editor.caret));
                    }
                } else {
                    let value = match &app.ui.edit_mode {
                        EditMode::Palette(state) => {
                            if app.text_ui {
                                let pad = field.width.min(3);
                                field.x += pad;
                                field.width -= pad;
                            }
                            &state.query
                        }
                        _ => &app.draft,
                    };
                    app.editor.click(value, field, pos.x, pos.y, inline);
                    if let Some(d) = &mut app.manip.text_draft {
                        d.selection = None;
                    }
                }
            }
            ModalBackdrop => app.cancel_inline_edit(),
            NotesArea if draft_damage(app) == NotesOnly => {
                let mut field = app.hits.find_rect(|h| *h == NotesArea).unwrap();
                if app.text_ui {
                    app.editor.flush();
                    let at = app.editor.drag_offset(&app.draft, field, pos.x, pos.y);
                    app.editor.caret = app.draft.floor_char_boundary(at);
                } else {
                    if field.width > 3 {
                        field = field.inner(Margin::new(1, 0));
                    }
                    app.editor.click(&app.draft, field, pos.x, pos.y, true);
                }
                return NotesOnly;
            }
            _ => return Ignored,
        }
        return Base;
    }
    match hit {
        RibbonTab(tab) => {
            app.ui.active_tab = tab;
            app.mark_dirty(DirtySlots::TOP);
        }
        // A double click on the brush keeps it for every following click.
        Action(ActionId::FormatPainter) | MiniToolbarAction(ActionId::FormatPainter)
            if app.clicks.record(pos).is_double() =>
        {
            if let Err(e) = super::canvas_edit::capture_format(app, true) {
                app.toasts.error(e.to_string());
            }
        }
        Action(id) => app.perform_action(id),
        FilmstripToggle => app.perform_action(ActionId::ToggleFilmstrip),
        FilmstripSlide(id) => {
            let before = (app.ui.focus_context, app.ui.active_tab);
            app.select_slide(id);
            app.sync_focus_context();
            let mut slots = DirtySlots::LEFT | DirtySlots::CANVAS | DirtySlots::NOTES;
            slots |= DirtySlots::STATUS | DirtySlots::RIGHT_DRAWER;
            if app.layout.filmstrip_overlay.is_some() || app.layout.right_drawer_overlay.is_some() {
                slots |= DirtySlots::OVERLAY;
            }
            if before != (app.ui.focus_context, app.ui.active_tab) {
                slots |= DirtySlots::TOP;
            }
            app.mark_dirty(slots);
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
        RibbonOverflow => app.toggle_menu(RibbonPopover::Overflow),
        StatusLayout => app.perform_action(ActionId::LayoutGallery),
        StatusPlay => app.perform_action(ActionId::PlayFromStart),
        StatusZoomOut => app.perform_action(ActionId::ZoomOut),
        StatusZoomIn => app.perform_action(ActionId::ZoomIn),
        StatusZoomFit => app.perform_action(ActionId::ZoomFit),
        StatusLang => app.perform_action(ActionId::ToggleLang),
        StatusTheme => app.perform_action(ActionId::ToggleTheme),
        StatusBadgeReload => app.perform_action(ActionId::ReloadDeck),
        MiniToolbarAction(id) => app.perform_action(id),
        SelectionRow(_) | SelectionEye(_) | SelectionLock(_) | SelectionRename(_)
        | SelectionMoveUp(_) | SelectionMoveDown(_) | SorterSlide(_) | SorterSection(_)
        | SectionHeader(_) | SectionToggle(_) | MasterPart(_) => {
            return selection_pane::handle_hit(app, hit)
        }
        TransitionPreset(_) | TransitionField(_) | TransitionApplyAll | AnimationRow(_)
        | AnimationAdd | AnimationEdit(_) | AnimationDelete(_) | AnimationUp(_)
        | AnimationDown(_) | ThemePickerRow(_) | ThemePickerBackdrop | MediaPlay(_) => {
            return theme_prefs::handle_hit(app, hit)
        }
        FocusExit => app.set_view_mode(ViewMode::Normal),
        StatusViewMode(mode) => app.set_view_mode(mode),
        StatusMouseCapture => app.perform_action(ActionId::ToggleMouseCapture),
        StatusZoomSlider => {
            if let Some(r) = app.hits.find_rect(|h| *h == StatusZoomSlider) {
                app.ui.zoom = super::chrome::zoom_from_slider(r, pos.x);
                app.ui.zoom_fit = false;
                app.zoom_drag = true;
            }
        }
        FilmstripDivider => {
            let mut divider = PaneDividerDrag::new();
            divider.start(0, pos.x, app.layout.left.width);
            app.ui.filmstrip_drag = Some(divider);
        }
        RightDrawerDivider => {
            let mut divider = PaneDividerDrag::new();
            divider.start(0, pos.x, app.layout.right_drawer.width);
            app.ui.drawer_drag = Some(divider);
        }
        // Canvas, drawer and find bar handlers consume their own hits before this pass.
        _ => return Ignored,
    }
    if matches!(
        hit,
        StatusZoomOut | StatusZoomIn | StatusZoomFit | StatusZoomSlider
    ) {
        app.mark_dirty(DirtySlots::CANVAS | DirtySlots::STATUS);
    }
    Base
}

fn drag(app: &mut StudioApp, pos: Position, hit: Option<StudioHit>, release: bool) -> InputOutcome {
    if app.zoom_drag {
        if let Some(r) = app.hits.find_rect(|h| *h == StudioHit::StatusZoomSlider) {
            app.ui.zoom = super::chrome::zoom_from_slider(r, pos.x);
        }
        app.zoom_drag &= !release;
        // The slider keeps the pointer, so canvas hits rebuild on release.
        let slots = DirtySlots::CANVAS | DirtySlots::STATUS;
        app.mark_dirty_preserve_hits(slots);
        if release {
            app.mark_dirty(slots);
        }
        return Base;
    }
    let max = app.layout.top.width / 2;
    if let Some(divider) = &mut app.ui.filmstrip_drag {
        if let Some(width) = divider.update(pos.x, 12, max.max(12)) {
            app.ui.filmstrip_width = Some(width);
        }
        if release {
            app.ui.filmstrip_drag = None;
        }
        return Base;
    }
    if let Some(divider) = &mut app.ui.drawer_drag {
        if let (Some(width), Some(drawer)) = (
            divider.update_reversed(pos.x, 24, max.max(24)),
            &mut app.right_drawer,
        ) {
            drawer.width = Some(width);
        }
        if release {
            app.ui.drawer_drag = None;
        }
        return Base;
    }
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

/// Type a tab's keytip, such as `H` or `JD`. Returns `false` when a modified shortcut
/// dismisses the tips so the caller can dispatch that shortcut instead of swallowing it.
fn keytip(app: &mut StudioApp, k: KeyEvent) -> bool {
    let ui = &mut app.ui;
    if k.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        ui.keytips_open = false;
        ui.keytip_prefix = None;
        return false;
    }
    let KeyCode::Char(c) = k.code else {
        ui.keytips_open = false;
        ui.keytip_prefix = None;
        return true;
    };
    let typed: String = ui
        .keytip_prefix
        .into_iter()
        .chain([c.to_ascii_uppercase()])
        .collect();
    let tabs = || RibbonTabId::STANDARD.iter().chain(ui.focus_context.tabs());
    if let Some(&tab) = tabs().find(|t| t.keytip() == typed) {
        ui.active_tab = tab;
    } else if typed.len() == 1 && tabs().any(|t| t.keytip().starts_with(&typed)) {
        ui.keytip_prefix = typed.chars().next();
        return true;
    }
    ui.keytips_open = false;
    ui.keytip_prefix = None;
    true
}

/// Tab with nothing selected picks the first shape, or the last one going back.
fn cycle_shape(app: &mut StudioApp, back: bool) {
    let Ok(shapes) = app.session.deck().shapes(app.ui.selected_slide_id) else {
        return;
    };
    let ids: Vec<u32> = shapes.iter().map(|s| s.id).collect();
    let Some(&id) = (if back { ids.last() } else { ids.first() }) else {
        return;
    };
    let next = app
        .ui
        .selected_shape_id
        .and_then(|cur| ids.iter().position(|&i| i == cur))
        .map_or(id, |i| {
            let n = ids.len();
            ids[if back { (i + n - 1) % n } else { (i + 1) % n }]
        });
    app.ui.table_cell = None;
    super::canvas_edit::select(app, [next]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio::StudioLayout;

    fn moved(app: &mut StudioApp, column: u16, row: u16) -> InputOutcome {
        let kind = MouseEventKind::Moved;
        let ev = MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        handle_event(app, Event::Mouse(ev), Rect::new(0, 0, 144, 43))
    }

    #[test]
    fn hover_marks_only_the_hit_slots_and_keeps_hits() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        app.layout = StudioLayout::compute(Rect::new(0, 0, 144, 43), &app.ui);
        app.hits.clear();
        app.hits.push(
            Rect::new(0, 0, 6, 1),
            StudioHit::RibbonTab(RibbonTabId::Home),
        );
        app.hits.push(
            Rect::new(6, 0, 6, 1),
            StudioHit::RibbonTab(RibbonTabId::Insert),
        );
        app.hits
            .push(Rect::new(0, 5, 6, 4), StudioHit::FilmstripSlide(1));
        app.hits
            .push(Rect::new(0, 9, 6, 4), StudioHit::FilmstripSlide(2));
        let hits = app.hits.entries().to_vec();
        let slots = |app: &mut StudioApp, column, row| {
            app.finish_paint();
            assert_eq!(moved(app, column, row), Base);
            assert!(app.preserve_hits && app.hits.entries() == hits.as_slice());
            app.dirty_slots
        };
        assert_eq!(slots(&mut app, 1, 0), DirtySlots::TOP | DirtySlots::STATUS);
        assert_eq!(slots(&mut app, 7, 0), DirtySlots::TOP | DirtySlots::STATUS);
        // Neither slide shows a tooltip, so the status bar stays.
        assert_eq!(
            slots(&mut app, 1, 6),
            DirtySlots::LEFT | DirtySlots::TOP | DirtySlots::STATUS
        );
        assert_eq!(slots(&mut app, 1, 10), DirtySlots::LEFT);
        app.finish_paint();
        assert_eq!(moved(&mut app, 1, 11), Ignored);
        assert_eq!(app.dirty_slots, DirtySlots::NONE);
        Ok(())
    }

    #[test]
    fn notes_typing_marks_notes_and_keeps_hits() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        app.perform_action(ActionId::EditNotes);
        app.finish_paint();
        let key = Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        assert_eq!(
            handle_event(&mut app, key, Rect::new(0, 0, 144, 43)),
            NotesOnly
        );
        assert_eq!(app.draft, "a");
        assert_eq!(app.dirty_slots, DirtySlots::NOTES);
        assert!(app.preserve_hits);
        Ok(())
    }
}
