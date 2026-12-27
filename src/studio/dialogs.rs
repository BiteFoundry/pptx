//! Structured modal forms shared by the pixel and text workspaces.
//!
//! A dialog is a column of typed fields above up to three buttons. The state
//! is plain data: callers build it, [`handle_dialog_event`] edits it with the
//! shared [`Editor`] so Hangul composition keeps working, and the submit
//! handler reads typed values back by field id.
use super::StudioHit;
use bitefoundry_pixel_ui::{cell_pixels, ui_font_px, DrawCtx, Rgba, StudioPalette, UiFontRole};
use bitefoundry_theme::SemanticStyles;
use bitefoundry_tui_chrome::{
    apply_backdrop_scrim, centered_modal_rect, draw_elevated_card, fill_surface, Editor,
    FrameStyles,
};
use bitefoundry_tui_mouse::HitMap;
use cosmic_text::Attrs;
use ratatui::{
    buffer::Buffer,
    crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind},
    layout::{Margin, Rect},
    style::Style,
    Frame,
};
use std::path::{Path, PathBuf};
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogKind {
    InsertTable,
    ChartEditor,
    PictureDialog,
    HyperlinkEditor,
    FormatBackground,
    SlideSize,
    HeaderFooter,
    DocProperties,
    FillTemplate,
    Sanitize,
    ImportMarkdown,
    SaveOverwriteConsent,
    SignatureMacroConsent,
    /// Size, position and rotation of the selected shape (F4).
    ShapeGeometry,
    Custom(&'static str),
    MergeDeck,
    DiffDeck,
    SplitDeck,
    Preferences,
    ThemeVariant,
    SectionAdd,
    SectionRename,
    ShapeRename,
    MasterRename,
    AnimationEdit,
    CustomShows,
}

#[derive(Debug, Clone)]
pub enum FieldKind {
    Text {
        value: String,
        placeholder: String,
        multiline: bool,
    },
    Number {
        value: String,
        min: Option<f64>,
        max: Option<f64>,
        step: f64,
        suffix: String,
    },
    Select {
        options: Vec<String>,
        selected: usize,
    },
    Checkbox {
        checked: bool,
    },
    /// Six hex digits with an optional leading `#`. Empty means none when allowed.
    ColorHex {
        value: String,
        allow_none: bool,
    },
    ChoiceButtons {
        options: Vec<String>,
        selected: usize,
    },
    /// An editable table. `cursor` is (row, column) into `rows`; every row has
    /// one cell per header.
    Grid {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
        cursor: (usize, usize),
        editing: bool,
        /// Style the first column as row labels.
        row_headers: bool,
        /// Allow Ctrl+Insert and Ctrl+Delete to add and remove rows and columns.
        allow_resize: bool,
    },
    /// A directory listing with a typed path. Entries are (name, is directory).
    FileList {
        dir: PathBuf,
        entries: Vec<(String, bool)>,
        selected: usize,
        filter_exts: Vec<String>,
        path_input: String,
    },
}

impl FieldKind {
    /// The text the shared editor changes while this field has focus.
    fn buffer(&self) -> Option<&String> {
        match self {
            Self::Text { value, .. }
            | Self::Number { value, .. }
            | Self::ColorHex { value, .. } => Some(value),
            Self::Grid {
                rows,
                cursor: (r, c),
                editing: true,
                ..
            } => rows.get(*r)?.get(*c),
            Self::FileList { path_input, .. } => Some(path_input),
            _ => None,
        }
    }

    fn buffer_mut(&mut self) -> Option<&mut String> {
        match self {
            Self::Text { value, .. }
            | Self::Number { value, .. }
            | Self::ColorHex { value, .. } => Some(value),
            Self::Grid {
                rows,
                cursor: (r, c),
                editing: true,
                ..
            } => rows.get_mut(*r)?.get_mut(*c),
            Self::FileList { path_input, .. } => Some(path_input),
            _ => None,
        }
    }

    fn multiline(&self) -> bool {
        matches!(
            self,
            Self::Text {
                multiline: true,
                ..
            }
        )
    }
}

#[derive(Debug, Clone)]
pub struct DialogField {
    pub id: String,
    pub label: String,
    pub kind: FieldKind,
    pub required: bool,
    pub error: Option<String>,
}

fn strings(options: &[&str]) -> Vec<String> {
    options.iter().map(|s| (*s).to_owned()).collect()
}

/// Whole numbers without a fraction, others with at most two decimals.
pub fn format_number(v: f64) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// `#RRGGBB` or `RRGGBB`.
pub fn parse_hex(value: &str) -> Option<[u8; 3]> {
    let hex = value.trim().trim_start_matches('#');
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

/// Visible entries of `dir`, directories first, files filtered by extension.
pub fn read_dir_entries(dir: &Path, filter_exts: &[String]) -> Vec<(String, bool)> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let is_dir = e.file_type().ok()?.is_dir();
            let ext = Path::new(&name).extension().and_then(|x| x.to_str());
            let shown = is_dir
                || filter_exts.is_empty()
                || ext.is_some_and(|x| filter_exts.iter().any(|f| f.eq_ignore_ascii_case(x)));
            (shown && !name.starts_with('.')).then_some((name, is_dir))
        })
        .collect();
    entries.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
    });
    entries
}

impl DialogField {
    fn new(id: &str, label: &str, kind: FieldKind) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind,
            required: false,
            error: None,
        }
    }

    pub fn text(id: &str, label: &str, value: impl Into<String>) -> Self {
        Self::new(
            id,
            label,
            FieldKind::Text {
                value: value.into(),
                placeholder: String::new(),
                multiline: false,
            },
        )
    }

    pub fn multiline(id: &str, label: &str, value: impl Into<String>) -> Self {
        let mut field = Self::text(id, label, value);
        if let FieldKind::Text { multiline, .. } = &mut field.kind {
            *multiline = true;
        }
        field
    }

    pub fn number(
        id: &str,
        label: &str,
        value: f64,
        range: (Option<f64>, Option<f64>),
        step: f64,
        suffix: &str,
    ) -> Self {
        Self::new(
            id,
            label,
            FieldKind::Number {
                value: format_number(value),
                min: range.0,
                max: range.1,
                step,
                suffix: suffix.into(),
            },
        )
    }

    pub fn select(id: &str, label: &str, options: &[&str], selected: usize) -> Self {
        Self::new(
            id,
            label,
            FieldKind::Select {
                options: strings(options),
                selected: selected.min(options.len().saturating_sub(1)),
            },
        )
    }

    pub fn checkbox(id: &str, label: &str, checked: bool) -> Self {
        Self::new(id, label, FieldKind::Checkbox { checked })
    }

    pub fn color(id: &str, label: &str, value: &str, allow_none: bool) -> Self {
        Self::new(
            id,
            label,
            FieldKind::ColorHex {
                value: value.into(),
                allow_none,
            },
        )
    }

    pub fn choice(id: &str, label: &str, options: &[&str], selected: usize) -> Self {
        Self::new(
            id,
            label,
            FieldKind::ChoiceButtons {
                options: strings(options),
                selected: selected.min(options.len().saturating_sub(1)),
            },
        )
    }

    /// Rows shorter than `headers` are padded so every row has one cell per column.
    pub fn grid(id: &str, label: &str, headers: Vec<String>, mut rows: Vec<Vec<String>>) -> Self {
        let cols = headers
            .len()
            .max(rows.iter().map(Vec::len).max().unwrap_or(0))
            .max(1);
        if rows.is_empty() {
            rows.push(vec![]);
        }
        for row in &mut rows {
            row.resize(cols, String::new());
        }
        let mut headers = headers;
        headers.resize(cols, String::new());
        Self::new(
            id,
            label,
            FieldKind::Grid {
                headers,
                rows,
                cursor: (0, 0),
                editing: false,
                row_headers: false,
                allow_resize: true,
            },
        )
    }

    pub fn file_list(id: &str, label: &str, dir: PathBuf, filter_exts: &[&str]) -> Self {
        let filter_exts = strings(filter_exts);
        Self::new(
            id,
            label,
            FieldKind::FileList {
                entries: read_dir_entries(&dir, &filter_exts),
                dir,
                selected: 0,
                filter_exts,
                path_input: String::new(),
            },
        )
    }

    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }

    pub fn placeholder(mut self, text: &str) -> Self {
        if let FieldKind::Text { placeholder, .. } = &mut self.kind {
            *placeholder = text.into();
        }
        self
    }

    pub fn row_headers(mut self) -> Self {
        if let FieldKind::Grid { row_headers, .. } = &mut self.kind {
            *row_headers = true;
        }
        self
    }

    fn check(&self, ko: bool) -> Option<String> {
        let msg = |en: &str, kr: &str| Some(if ko { kr } else { en }.to_owned());
        match &self.kind {
            FieldKind::Text { value, .. } if self.required && value.trim().is_empty() => {
                msg("Required", "필수 항목입니다")
            }
            FieldKind::Number {
                value, min, max, ..
            } => {
                let v = value.trim();
                if v.is_empty() {
                    return if self.required {
                        msg("Required", "필수 항목입니다")
                    } else {
                        None
                    };
                }
                match v.parse::<f64>() {
                    Ok(n) if n.is_finite() => {
                        if min.is_some_and(|m| n < m) || max.is_some_and(|m| n > m) {
                            let range = format!(
                                "{}–{}",
                                min.map_or(String::new(), format_number),
                                max.map_or(String::new(), format_number)
                            );
                            Some(if ko {
                                format!("범위: {range}")
                            } else {
                                format!("Range: {range}")
                            })
                        } else {
                            None
                        }
                    }
                    _ => msg("Enter a number", "숫자를 입력하세요"),
                }
            }
            FieldKind::ColorHex { value, allow_none } => {
                if value.trim().is_empty() && (*allow_none || !self.required) {
                    None
                } else if parse_hex(value).is_none() {
                    msg("Use #RRGGBB", "#RRGGBB 형식으로 입력하세요")
                } else {
                    None
                }
            }
            FieldKind::FileList {
                path_input,
                entries,
                selected,
                ..
            } if self.required
                && path_input.trim().is_empty()
                && !entries.get(*selected).is_some_and(|e| !e.1) =>
            {
                msg("Choose a file", "파일을 선택하세요")
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DialogState {
    pub kind: DialogKind,
    pub title: String,
    pub subtitle: Option<String>,
    pub fields: Vec<DialogField>,
    pub focus: usize,
    /// 0 = confirm, 1 = cancel, 2 = secondary. `None` while a field has focus.
    pub focus_button: Option<usize>,
    pub confirm_label: String,
    pub secondary_label: Option<String>,
    pub cancel_label: String,
    /// First field to show. Painters still keep the focused field visible.
    pub scroll: usize,
    pub error: Option<String>,
    pub target_id: Option<u32>,
    pub target_path: Option<PathBuf>,
    /// Free-form data the opener passes to the submit handler.
    pub payload_tag: String,
    /// Language of validation messages.
    pub ko: bool,
}

/// What the caller does after an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogOutcome {
    Ignored,
    Redraw,
    Submit { secondary: bool },
    Cancel,
}

impl DialogState {
    pub fn new(
        kind: DialogKind,
        ko: bool,
        title: impl Into<String>,
        fields: Vec<DialogField>,
    ) -> Self {
        let focus_button = fields.is_empty().then_some(0);
        Self {
            kind,
            title: title.into(),
            subtitle: None,
            fields,
            focus: 0,
            focus_button,
            confirm_label: if ko { "확인" } else { "OK" }.into(),
            secondary_label: None,
            cancel_label: if ko { "취소" } else { "Cancel" }.into(),
            scroll: 0,
            error: None,
            target_id: None,
            target_path: None,
            payload_tag: String::new(),
            ko,
        }
    }

    /// A question without fields. The confirm button starts focused.
    pub fn confirm(
        kind: DialogKind,
        ko: bool,
        title: impl Into<String>,
        message: impl Into<String>,
        confirm_label: impl Into<String>,
    ) -> Self {
        let mut state = Self::new(kind, ko, title, vec![]);
        state.subtitle = Some(message.into());
        state.confirm_label = confirm_label.into();
        state
    }

    /// Byte length of the focused field's text, where the caret starts.
    pub fn focused_len(&self) -> usize {
        self.fields
            .get(self.focus)
            .filter(|_| self.focus_button.is_none())
            .and_then(|f| f.kind.buffer())
            .map_or(0, String::len)
    }

    pub fn field(&self, id: &str) -> Option<&DialogField> {
        self.fields.iter().find(|f| f.id == id)
    }

    pub fn field_mut(&mut self, id: &str) -> Option<&mut DialogField> {
        self.fields.iter_mut().find(|f| f.id == id)
    }

    /// Text, number, color or typed path. A choice yields its label.
    pub fn text(&self, id: &str) -> &str {
        match self.field(id).map(|f| &f.kind) {
            Some(FieldKind::Select { .. } | FieldKind::ChoiceButtons { .. }) => {
                self.selected_label(id)
            }
            Some(kind) => kind.buffer().map_or("", String::as_str),
            None => "",
        }
    }

    pub fn number(&self, id: &str) -> Option<f64> {
        self.text(id)
            .trim()
            .parse()
            .ok()
            .filter(|n: &f64| n.is_finite())
    }

    pub fn checked(&self, id: &str) -> bool {
        matches!(
            self.field(id).map(|f| &f.kind),
            Some(FieldKind::Checkbox { checked: true })
        )
    }

    pub fn selected(&self, id: &str) -> usize {
        match self.field(id).map(|f| &f.kind) {
            Some(
                FieldKind::Select { selected, .. }
                | FieldKind::ChoiceButtons { selected, .. }
                | FieldKind::FileList { selected, .. },
            ) => *selected,
            _ => 0,
        }
    }

    pub fn selected_label(&self, id: &str) -> &str {
        match self.field(id).map(|f| &f.kind) {
            Some(
                FieldKind::Select { options, selected }
                | FieldKind::ChoiceButtons { options, selected },
            ) => options.get(*selected).map_or("", String::as_str),
            Some(FieldKind::FileList {
                entries, selected, ..
            }) => entries.get(*selected).map_or("", |e| e.0.as_str()),
            _ => "",
        }
    }

    /// Headers and rows of a grid field.
    pub fn grid(&self, id: &str) -> Option<(&[String], &[Vec<String>])> {
        match self.field(id).map(|f| &f.kind) {
            Some(FieldKind::Grid { headers, rows, .. }) => Some((headers, rows)),
            _ => None,
        }
    }

    /// The typed path, else the selected file, resolved against the listed directory.
    pub fn file_path(&self, id: &str) -> Option<PathBuf> {
        let Some(FieldKind::FileList {
            dir,
            entries,
            selected,
            path_input,
            ..
        }) = self.field(id).map(|f| &f.kind)
        else {
            return None;
        };
        let typed = path_input.trim();
        if !typed.is_empty() {
            return Some(dir.join(typed));
        }
        entries
            .get(*selected)
            .filter(|e| !e.1)
            .map(|e| dir.join(&e.0))
    }

    /// Mark a field invalid and move focus to it.
    pub fn set_field_error(&mut self, id: &str, msg: impl Into<String>) {
        let msg = msg.into();
        if let Some(i) = self.fields.iter().position(|f| f.id == id) {
            self.fields[i].error = Some(msg.clone());
            self.focus = i;
            self.focus_button = None;
        }
        self.error = Some(msg);
    }

    /// Check every field, focusing the first invalid one.
    pub fn validate(&mut self) -> bool {
        self.error = None;
        let ko = self.ko;
        for f in &mut self.fields {
            f.error = f.check(ko);
        }
        let Some(i) = self.fields.iter().position(|f| f.error.is_some()) else {
            return true;
        };
        self.focus = i;
        self.focus_button = None;
        self.error = self.fields[i].error.clone();
        false
    }

    /// Buttons in Tab order.
    fn buttons(&self) -> Vec<usize> {
        let mut order = vec![0];
        if self.secondary_label.is_some() {
            order.push(2);
        }
        order.push(1);
        order
    }

    fn button_label(&self, button: usize) -> &str {
        match button {
            0 => &self.confirm_label,
            2 => self.secondary_label.as_deref().unwrap_or_default(),
            _ => &self.cancel_label,
        }
    }

    fn first_of(&self, pred: impl Fn(&FieldKind) -> bool) -> Option<usize> {
        self.fields.iter().position(|f| pred(&f.kind))
    }
}

fn focus_field(state: &mut DialogState, editor: &mut Editor, i: usize) {
    stop_cell_edit(state, editor);
    state.focus = i;
    state.focus_button = None;
    editor.flush();
    editor.caret = state.fields[i].kind.buffer().map_or(0, String::len);
}

fn stop_cell_edit(state: &mut DialogState, editor: &mut Editor) {
    if let Some(FieldKind::Grid { editing, .. }) = state
        .fields
        .get_mut(state.focus)
        .map(|f| &mut f.kind)
        .filter(|_| state.focus_button.is_none())
    {
        if *editing {
            editor.flush();
            *editing = false;
        }
    }
}

/// Move through the fields and then the buttons, wrapping at both ends.
fn move_focus(state: &mut DialogState, editor: &mut Editor, delta: isize) {
    stop_cell_edit(state, editor);
    let buttons = state.buttons();
    let n = state.fields.len();
    let stops = n + buttons.len();
    let pos = match state.focus_button {
        Some(b) => n + buttons.iter().position(|&x| x == b).unwrap_or(0),
        None => state.focus.min(n.saturating_sub(1)),
    };
    let next = (pos as isize + delta).rem_euclid(stops as isize) as usize;
    if next < n {
        focus_field(state, editor, next);
    } else {
        editor.flush();
        state.focus_button = Some(buttons[next - n]);
    }
}

fn submit(state: &mut DialogState, editor: &mut Editor, secondary: bool) -> DialogOutcome {
    stop_cell_edit(state, editor);
    editor.flush();
    if state.validate() {
        DialogOutcome::Submit { secondary }
    } else {
        editor.caret = state.fields[state.focus]
            .kind
            .buffer()
            .map_or(0, String::len);
        DialogOutcome::Redraw
    }
}

fn press(state: &mut DialogState, editor: &mut Editor, button: usize) -> DialogOutcome {
    match button {
        0 => submit(state, editor, false),
        2 => submit(state, editor, true),
        _ => DialogOutcome::Cancel,
    }
}

fn cycle(options: usize, selected: &mut usize, delta: isize) {
    if options > 0 {
        *selected = (*selected as isize + delta).rem_euclid(options as isize) as usize;
    }
}

fn open_dir(kind: &mut FieldKind, dir: PathBuf) {
    if let FieldKind::FileList {
        dir: current,
        entries,
        selected,
        filter_exts,
        path_input,
    } = kind
    {
        *entries = read_dir_entries(&dir, filter_exts);
        *current = dir;
        *selected = 0;
        path_input.clear();
    }
}

/// Open the selected directory, or take the selected file. Returns true when
/// a file was chosen.
fn activate_entry(kind: &mut FieldKind) -> bool {
    let FieldKind::FileList {
        dir,
        entries,
        selected,
        path_input,
        ..
    } = kind
    else {
        return false;
    };
    if !path_input.trim().is_empty() {
        return true;
    }
    match entries.get(*selected).cloned() {
        Some((name, true)) => {
            let next = dir.join(name);
            open_dir(kind, next);
            false
        }
        Some((name, false)) => {
            *path_input = name;
            true
        }
        None => false,
    }
}

fn parent_dir(kind: &mut FieldKind) {
    if let FieldKind::FileList { dir, .. } = kind {
        if let Some(parent) = dir.parent().map(Path::to_path_buf) {
            open_dir(kind, parent);
        }
    }
}

fn grid_key(state: &mut DialogState, editor: &mut Editor, k: KeyEvent) -> Option<DialogOutcome> {
    use DialogOutcome::*;
    use KeyCode::*;
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let shift = k.modifiers.contains(KeyModifiers::SHIFT);
    let FieldKind::Grid {
        headers,
        rows,
        cursor,
        editing,
        allow_resize,
        ..
    } = &mut state.fields[state.focus].kind
    else {
        return None;
    };
    let (nr, nc) = (rows.len(), headers.len());
    let (r, c) = *cursor;
    let flat = r * nc + c;
    let step = |delta: isize| -> Option<(usize, usize)> {
        let i = flat.checked_add_signed(delta).filter(|i| *i < nr * nc)?;
        Some((i / nc, i % nc))
    };
    let mut code = k.code;
    if *editing {
        match code {
            Enter if ctrl => return Some(submit(state, editor, false)),
            // Leaving the cell keeps its text. Enter then moves down like Down.
            Esc | Enter | Up | Down | Tab | BackTab => {
                editor.flush();
                *editing = false;
                if code == Esc {
                    return Some(Redraw);
                }
                if code == Enter {
                    code = Down;
                }
            }
            _ => {
                editor.edit(&mut rows[r][c], k, true);
                return Some(Redraw);
            }
        }
    }
    match code {
        Up => cursor.0 = r.saturating_sub(1),
        Down => cursor.0 = (r + 1).min(nr - 1),
        Left => cursor.1 = c.saturating_sub(1),
        Right => cursor.1 = (c + 1).min(nc - 1),
        Home => cursor.1 = 0,
        End => cursor.1 = nc - 1,
        Tab | BackTab => match step(if k.code == Tab { 1 } else { -1 }) {
            Some(next) => *cursor = next,
            None => move_focus(state, editor, if k.code == Tab { 1 } else { -1 }),
        },
        Insert if ctrl && *allow_resize => {
            if shift {
                headers.insert(c + 1, String::new());
                for row in rows.iter_mut() {
                    row.insert(c + 1, String::new());
                }
                cursor.1 = c + 1;
            } else {
                rows.insert(r + 1, vec![String::new(); nc]);
                cursor.0 = r + 1;
            }
        }
        Delete if ctrl && *allow_resize => {
            if shift && nc > 1 {
                headers.remove(c);
                for row in rows.iter_mut() {
                    row.remove(c);
                }
                cursor.1 = c.min(nc - 2);
            } else if !shift && nr > 1 {
                rows.remove(r);
                cursor.0 = r.min(nr - 2);
            }
        }
        Enter if ctrl => return Some(submit(state, editor, false)),
        Enter | F(2) => {
            *editing = true;
            editor.flush();
            editor.caret = rows[r][c].len();
        }
        Delete | Backspace => rows[r][c].clear(),
        Char(_)
            if !k
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            *editing = true;
            let cell = &mut rows[r][c];
            cell.clear();
            editor.flush();
            editor.caret = 0;
            editor.edit(cell, k, true);
        }
        Esc => return Some(Cancel),
        _ => return Some(Ignored),
    }
    Some(Redraw)
}

fn key(state: &mut DialogState, editor: &mut Editor, k: KeyEvent) -> DialogOutcome {
    use DialogOutcome::*;
    use KeyCode::*;
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    if let Some(b) = state.focus_button {
        return match k.code {
            Enter | Char(' ') => press(state, editor, b),
            Esc => Cancel,
            Tab | Right | Down => {
                move_focus(state, editor, 1);
                Redraw
            }
            BackTab | Left | Up => {
                move_focus(state, editor, -1);
                Redraw
            }
            _ => Ignored,
        };
    }
    if state.fields.is_empty() {
        return Ignored;
    }
    state.focus = state.focus.min(state.fields.len() - 1);
    if let Some(outcome) = grid_key(state, editor, k) {
        return outcome;
    }
    let kind = &state.fields[state.focus].kind;
    // Lists and multi-line text use Enter and the arrows themselves.
    let lines = kind.multiline() || matches!(kind, FieldKind::FileList { .. });
    match k.code {
        Esc => return Cancel,
        Enter if ctrl || !lines => return submit(state, editor, false),
        Tab | BackTab => {
            move_focus(state, editor, if k.code == Tab { 1 } else { -1 });
            return Redraw;
        }
        Up | Down if !lines => {
            move_focus(state, editor, if k.code == Up { -1 } else { 1 });
            return Redraw;
        }
        _ => {}
    }
    let field = &mut state.fields[state.focus].kind;
    match field {
        FieldKind::Text {
            value,
            multiline: true,
            ..
        } => match k.code {
            Enter => editor.paste(value, "\n", true),
            Up | Down => {
                editor.vertical(value, k.code == Down);
            }
            _ => {
                editor.edit(value, k, true);
            }
        },
        FieldKind::Checkbox { checked } if k.code == Char(' ') => *checked = !*checked,
        FieldKind::Select { options, selected }
        | FieldKind::ChoiceButtons { options, selected } => match k.code {
            Char(' ') | Right => cycle(options.len(), selected, 1),
            Left => cycle(options.len(), selected, -1),
            _ => return Ignored,
        },
        FieldKind::Number {
            value,
            min,
            max,
            step,
            ..
        } => match k.code {
            Left | Right => {
                let delta = if k.code == Left { -*step } else { *step };
                let n = value.trim().parse::<f64>().unwrap_or(0.) + delta;
                let n = n.max(min.unwrap_or(f64::MIN)).min(max.unwrap_or(f64::MAX));
                *value = format_number(n);
                editor.caret = value.len();
            }
            Char(c) if !(c.is_ascii_digit() || matches!(c, '.' | '-')) => return Ignored,
            _ => {
                editor.edit(value, k, false);
            }
        },
        FieldKind::ColorHex { value, .. } => match k.code {
            Char(c) if !(c.is_ascii_hexdigit() || c == '#') => return Ignored,
            _ => {
                editor.edit(value, k, false);
            }
        },
        FieldKind::FileList {
            entries,
            selected,
            path_input,
            ..
        } => match k.code {
            Up | Down | PageUp | PageDown => {
                let delta = match k.code {
                    Up => -1,
                    Down => 1,
                    PageUp => -8,
                    _ => 8,
                };
                *selected = selected
                    .saturating_add_signed(delta)
                    .min(entries.len().saturating_sub(1));
                path_input.clear();
                editor.caret = 0;
            }
            Backspace if path_input.is_empty() => parent_dir(field),
            Enter => {
                if activate_entry(field) {
                    editor.caret = field.buffer().map_or(0, String::len);
                    return submit(state, editor, false);
                }
                editor.caret = 0;
            }
            _ => {
                editor.edit(path_input, k, true);
            }
        },
        FieldKind::Text { value, .. } => {
            editor.edit(value, k, true);
        }
        FieldKind::Checkbox { .. } | FieldKind::Grid { .. } => return Ignored,
    }
    Redraw
}

fn click(
    state: &mut DialogState,
    editor: &mut Editor,
    hits: &HitMap<StudioHit>,
    x: u16,
    y: u16,
) -> DialogOutcome {
    use DialogOutcome::*;
    use StudioHit::*;
    let Some(hit) = hits.hit(x, y) else {
        return Ignored;
    };
    match hit {
        DialogButton(b) => return press(state, editor, b),
        ModalConfirm(true) => return submit(state, editor, false),
        ModalConfirm(false) | ModalBackdrop => return Cancel,
        DialogField(i) if i < state.fields.len() => {
            let again = state.focus_button.is_none() && state.focus == i;
            focus_field(state, editor, i);
            let rect = hits.find_rect(|h| *h == DialogField(i)).unwrap_or_default();
            let kind = &mut state.fields[i].kind;
            let multiline = kind.multiline();
            match kind {
                FieldKind::Checkbox { checked } => *checked = !*checked,
                FieldKind::ChoiceButtons { options, selected } if rect.width > 0 => {
                    let n = options.len().max(1);
                    *selected = (usize::from(x - rect.x) * n / usize::from(rect.width)).min(n - 1);
                }
                FieldKind::Select { options, selected } if again => {
                    cycle(options.len(), selected, 1);
                }
                _ => {
                    if let Some(value) = kind.buffer() {
                        editor.click(value, rect, x, y, multiline);
                    }
                }
            }
        }
        DialogGridCell(r, c) => {
            let Some(i) = state.first_of(|k| matches!(k, FieldKind::Grid { .. })) else {
                return Ignored;
            };
            let again = state.focus_button.is_none() && state.focus == i;
            if !again {
                focus_field(state, editor, i);
            }
            stop_cell_edit(state, editor);
            if let FieldKind::Grid {
                rows,
                cursor,
                editing,
                ..
            } = &mut state.fields[i].kind
            {
                let Some(cell) = rows.get(r).and_then(|row| row.get(c)) else {
                    return Ignored;
                };
                if again && *cursor == (r, c) {
                    *editing = true;
                    editor.caret = cell.len();
                }
                *cursor = (r, c);
            }
        }
        FileBrowserEntry(_) | FileBrowserUp => {
            let Some(i) = state.first_of(|k| matches!(k, FieldKind::FileList { .. })) else {
                return Ignored;
            };
            focus_field(state, editor, i);
            let kind = &mut state.fields[i].kind;
            if let FileBrowserEntry(e) = hit {
                let FieldKind::FileList {
                    selected,
                    path_input,
                    entries,
                    ..
                } = kind
                else {
                    return Ignored;
                };
                if e >= entries.len() {
                    return Ignored;
                }
                let again = *selected == e;
                *selected = e;
                path_input.clear();
                if again && activate_entry(kind) {
                    editor.caret = kind.buffer().map_or(0, String::len);
                    return submit(state, editor, false);
                }
            } else {
                parent_dir(kind);
            }
            editor.caret = 0;
        }
        _ => return Ignored,
    }
    Redraw
}

/// Apply one terminal event to an open dialog.
pub fn handle_dialog_event(
    state: &mut DialogState,
    editor: &mut Editor,
    ev: &Event,
    hits: &HitMap<StudioHit>,
) -> DialogOutcome {
    use DialogOutcome::*;
    match ev {
        Event::Key(k) => key(state, editor, *k),
        Event::Mouse(m) => match m.kind {
            MouseEventKind::Down(MouseButton::Left) => click(state, editor, hits, m.column, m.row),
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let down = m.kind == MouseEventKind::ScrollDown;
                let last = state.fields.len().saturating_sub(1);
                state.scroll = if down {
                    (state.scroll + 1).min(last)
                } else {
                    state.scroll.saturating_sub(1)
                };
                Redraw
            }
            _ => Ignored,
        },
        Event::Paste(s) if state.focus_button.is_none() => {
            let Some(field) = state.fields.get_mut(state.focus) else {
                return Ignored;
            };
            if let FieldKind::Grid {
                rows,
                cursor: (r, c),
                editing,
                ..
            } = &mut field.kind
            {
                if !*editing {
                    *editing = true;
                    editor.caret = rows[*r][*c].len();
                }
            }
            let multiline = field.kind.multiline();
            match field.kind.buffer_mut() {
                Some(value) => {
                    editor.paste(value, s, multiline);
                    super::clipboard::text_pasted(s, multiline);
                    Redraw
                }
                None => Ignored,
            }
        }
        _ => Ignored,
    }
}

// ---- Layout shared by both painters -------------------------------------------------------

const MAX_WIDTH: u16 = 76;
const LIST_ROWS: u16 = 6;

fn field_rows(f: &DialogField) -> u16 {
    match &f.kind {
        FieldKind::Text {
            multiline: true, ..
        } => 4,
        FieldKind::Grid { rows, .. } => 1 + (rows.len() as u16).clamp(1, LIST_ROWS),
        FieldKind::FileList { .. } => 2 + LIST_ROWS,
        _ => 1,
    }
}

struct Slots {
    card: Rect,
    title: Rect,
    subtitle: Rect,
    /// Field index, label cell and input area.
    fields: Vec<(usize, Rect, Rect)>,
    error: Rect,
    /// Button id and rect.
    buttons: Vec<(usize, Rect)>,
}

fn take_top(area: &mut Rect, rows: u16) -> Rect {
    let rows = rows.min(area.height);
    let top = Rect {
        height: rows,
        ..*area
    };
    area.y += rows;
    area.height -= rows;
    top
}

fn take_bottom(area: &mut Rect, rows: u16) -> Rect {
    let rows = rows.min(area.height);
    area.height -= rows;
    Rect::new(area.x, area.bottom(), area.width, rows)
}

fn slots(state: &DialogState, area: Rect, pad: Margin, title_rows: u16) -> Slots {
    let heights: Vec<u16> = state.fields.iter().map(field_rows).collect();
    let subtitle_rows = if state.subtitle.is_some() { 2 } else { 0 };
    let error_rows = u16::from(state.error.is_some());
    let want = 2 * pad.vertical
        + title_rows
        + subtitle_rows
        + heights.iter().sum::<u16>()
        + error_rows
        + 2;
    let card = centered_modal_rect(area, MAX_WIDTH, want);
    let mut body = card.inner(pad);
    let title = take_top(&mut body, title_rows);
    let subtitle = take_top(&mut body, subtitle_rows);
    let button_row = take_bottom(&mut body, 1);
    take_bottom(&mut body, 1);
    let error = take_bottom(&mut body, error_rows);
    let label_w = state
        .fields
        .iter()
        .map(|f| f.label.width() as u16)
        .max()
        .unwrap_or(0)
        .min(body.width / 3);
    // Start at the requested scroll, then advance until the focused field fits.
    let n = state.fields.len();
    let focus = state.focus.min(n.saturating_sub(1));
    let mut start = state.scroll.min(focus);
    while start < focus && heights[start..=focus].iter().sum::<u16>() > body.height {
        start += 1;
    }
    let mut fields = vec![];
    for (i, f) in state.fields.iter().enumerate().skip(start) {
        let h = field_rows(f);
        if h > body.height && !fields.is_empty() || body.height == 0 {
            break;
        }
        let mut row = take_top(&mut body, h);
        let label = Rect::new(row.x, row.y, label_w, 1);
        row.x += label_w + u16::from(label_w > 0);
        row.width = row.width.saturating_sub(label_w + u16::from(label_w > 0));
        fields.push((i, label, row));
    }
    let mut buttons = vec![];
    let mut right = button_row.right();
    for b in [0, 1, 2] {
        if b == 2 && state.secondary_label.is_none() {
            continue;
        }
        let w = (state.button_label(b).width() as u16 + 4).min(right - button_row.x);
        right -= w;
        buttons.push((b, Rect::new(right, button_row.y, w, button_row.height)));
        right = right.saturating_sub(1).max(button_row.x);
    }
    Slots {
        card,
        title,
        subtitle,
        fields,
        error,
        buttons,
    }
}

/// Columns of a grid that fit, starting so the cursor column is visible.
fn grid_window(cols: usize, cursor: usize, width: u16, row_headers: bool) -> (usize, u16) {
    let col_w = (width / cols.max(1) as u16).clamp(6, 14);
    let fit = usize::from((width / col_w).max(1));
    let first = if row_headers && cursor < fit {
        0
    } else {
        cursor.saturating_sub(fit - 1)
    };
    (first, col_w)
}

fn list_window(len: usize, selected: usize, rows: usize) -> usize {
    selected
        .saturating_sub(rows.saturating_sub(1))
        .min(len.saturating_sub(rows))
}

/// Byte offset where a single line starts so the caret stays visible.
fn visible_start(editor: &Editor, value: &str, width: u16, focused: bool) -> usize {
    if focused {
        editor.scroll_start(value, width)
    } else {
        0
    }
}

fn clip(text: &str, width: u16) -> String {
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > usize::from(width) {
            break;
        }
        used += w;
        out.push(ch);
    }
    out
}

fn button_hit(state: &DialogState, b: usize) -> StudioHit {
    if state.fields.is_empty() && b != 2 {
        StudioHit::ModalConfirm(b == 0)
    } else {
        StudioHit::DialogButton(b)
    }
}

// ---- Painters -------------------------------------------------------------------------------

/// What a painted piece is. Each backend maps roles to its own colors.
#[derive(Clone, Copy)]
pub(super) enum Role {
    /// The find bar background.
    Bar,
    Subtitle,
    /// Field labels; also the error line and other muted text.
    Label {
        focused: bool,
        error: bool,
    },
    /// An editable value and its frame.
    Value {
        focused: bool,
    },
    Hint,
    Choice {
        on: bool,
        focused: bool,
    },
    Header,
    Cell {
        active: bool,
        row_header: bool,
    },
    Row {
        selected: bool,
    },
    Button {
        primary: bool,
        focused: bool,
    },
}

/// Drawing primitives of one backend. [`paint_body`] lays out the fields once
/// for both, so the two painters always record the same hits.
pub(super) trait Surface {
    fn fill(&mut self, r: Rect, role: Role);
    fn text(&mut self, r: Rect, text: &str, role: Role);
    fn checkbox(&mut self, r: Rect, checked: bool, focused: bool);
    fn swatch(&mut self, r: Rect, rgb: Option<[u8; 3]>);
}

/// A one-line value scrolled so the caret stays visible, or its hint when empty.
pub(super) fn edit_line(
    g: &mut impl Surface,
    editor: &Editor,
    r: Rect,
    value: &str,
    hint: &str,
    focused: bool,
) -> Option<(u16, u16)> {
    if value.is_empty() {
        g.text(r, hint, Role::Hint);
    } else {
        let start = visible_start(editor, value, r.width, focused);
        g.text(r, &value[start..], Role::Value { focused });
    }
    focused.then(|| caret_cell(editor, value, r, false))
}

/// Subtitle, fields, error line and buttons with their hits. Returns the caret cell.
fn paint_body(
    g: &mut impl Surface,
    state: &DialogState,
    editor: &Editor,
    s: &Slots,
    area: Rect,
    hits: &mut HitMap<StudioHit>,
) -> Option<(u16, u16)> {
    use StudioHit::*;
    hits.push(area, ModalBackdrop);
    hits.push(s.card, ModalCard);
    if let Some(sub) = &state.subtitle {
        g.text(s.subtitle, sub, Role::Subtitle);
    }
    let mut cursor = None;
    for &(i, label, input) in &s.fields {
        let field = &state.fields[i];
        let focused = state.focus_button.is_none() && state.focus == i;
        let error = field.error.is_some();
        g.text(label, &field.label, Role::Label { focused, error });
        let value_role = Role::Value { focused };
        let mut inner = input.inner(Margin::new(1, 0));
        match &field.kind {
            FieldKind::Text {
                value,
                placeholder,
                multiline,
            } => {
                hits.push(input, DialogField(i));
                g.fill(input, value_role);
                if !*multiline {
                    cursor = edit_line(g, editor, inner, value, placeholder, focused).or(cursor);
                    continue;
                }
                if value.is_empty() {
                    g.text(inner, placeholder, Role::Hint);
                }
                for (row, line) in inner.rows().zip(value.split('\n')) {
                    g.text(row, line, value_role);
                }
                if focused {
                    cursor = Some(caret_cell(editor, value, inner, true));
                }
            }
            FieldKind::Number { value, suffix, .. } => {
                hits.push(input, DialogField(i));
                g.fill(input, value_role);
                g.text(inner, &format!("{value} {suffix}"), value_role);
                if focused {
                    cursor = Some(caret_cell(editor, value, inner, false));
                }
            }
            FieldKind::ColorHex { value, .. } => {
                hits.push(input, DialogField(i));
                g.fill(input, value_role);
                g.swatch(take_left(&mut inner, 3), parse_hex(value));
                cursor = edit_line(g, editor, inner, value, "", focused).or(cursor);
            }
            FieldKind::Checkbox { checked } => {
                hits.push(input, DialogField(i));
                g.checkbox(input, *checked, focused);
            }
            FieldKind::Select { options, selected } => {
                hits.push(input, DialogField(i));
                g.fill(input, value_role);
                let label = options.get(*selected).map_or("", String::as_str);
                g.text(inner, &format!("‹ {label} ›"), value_role);
            }
            FieldKind::ChoiceButtons { options, selected } => {
                hits.push(input, DialogField(i));
                let n = options.len().max(1) as u16;
                for (k, option) in options.iter().enumerate() {
                    let x0 = input.x + input.width * k as u16 / n;
                    let x1 = input.x + input.width * (k as u16 + 1) / n;
                    let r = Rect::new(x0, input.y, (x1 - x0).saturating_sub(1), 1);
                    let role = Role::Choice {
                        on: k == *selected,
                        focused,
                    };
                    g.fill(r, role);
                    g.text(r.inner(Margin::new(1, 0)), option, role);
                }
            }
            FieldKind::Grid {
                headers,
                rows,
                cursor: (cr, cc),
                editing,
                row_headers,
                ..
            } => {
                let (first, col_w) = grid_window(headers.len(), *cc, input.width, *row_headers);
                let body_rows = usize::from(input.height.saturating_sub(1));
                let top = list_window(rows.len(), *cr, body_rows);
                let x_of = |k: usize| input.x + (k - first) as u16 * col_w;
                let fits = |k: usize| x_of(k) + col_w <= input.right();
                for (k, header) in headers
                    .iter()
                    .enumerate()
                    .skip(first)
                    .take_while(|e| fits(e.0))
                {
                    let name = if header.is_empty() {
                        column_name(k)
                    } else {
                        header.clone()
                    };
                    g.text(
                        Rect::new(x_of(k), input.y, col_w - 1, 1),
                        &name,
                        Role::Header,
                    );
                }
                let shown = rows.iter().enumerate().skip(top).take(body_rows);
                for (y, (r, row)) in (input.y + 1..).zip(shown) {
                    for (k, value) in row.iter().enumerate().skip(first).take_while(|e| fits(e.0)) {
                        let c = Rect::new(x_of(k), y, col_w - 1, 1);
                        hits.push(c, DialogGridCell(r, k));
                        let active = focused && (r, k) == (*cr, *cc);
                        let role = Role::Cell {
                            active,
                            row_header: k == 0 && *row_headers,
                        };
                        g.fill(c, role);
                        let live = active && *editing;
                        let start = visible_start(editor, value, c.width, live);
                        g.text(c, &value[start..], role);
                        if live {
                            cursor = Some(caret_cell(editor, value, c, false));
                        }
                    }
                }
            }
            FieldKind::FileList {
                dir,
                entries,
                selected,
                path_input,
                ..
            } => {
                let mut rest = input;
                let path_row = take_top(&mut rest, 1);
                hits.push(path_row, DialogField(i));
                g.fill(path_row, value_role);
                let hint = dir.display().to_string();
                let inner = path_row.inner(Margin::new(1, 0));
                cursor = edit_line(g, editor, inner, path_input, &hint, focused).or(cursor);
                let muted = Role::Label {
                    focused: false,
                    error: false,
                };
                if dir.parent().is_some() {
                    let up = take_top(&mut rest, 1);
                    hits.push(up, FileBrowserUp);
                    g.text(up.inner(Margin::new(1, 0)), "..", muted);
                }
                let top = list_window(entries.len(), *selected, usize::from(rest.height));
                for (row, (e, (name, is_dir))) in
                    rest.rows().zip(entries.iter().enumerate().skip(top))
                {
                    hits.push(row, FileBrowserEntry(e));
                    let role = Role::Row {
                        selected: e == *selected,
                    };
                    g.fill(row, role);
                    let suffix = if *is_dir { "/" } else { "" };
                    g.text(
                        row.inner(Margin::new(1, 0)),
                        &format!("{name}{suffix}"),
                        role,
                    );
                }
            }
        }
    }
    if let Some(err) = &state.error {
        let role = Role::Label {
            focused: false,
            error: true,
        };
        g.text(s.error, err, role);
    }
    for &(b, r) in &s.buttons {
        let role = Role::Button {
            primary: b == 0,
            focused: state.focus_button == Some(b),
        };
        g.fill(r, role);
        let label = state.button_label(b);
        let mut centered = r;
        take_left(
            &mut centered,
            r.width.saturating_sub(label.width() as u16) / 2,
        );
        g.text(centered, label, role);
        hits.push(r, button_hit(state, b));
    }
    cursor
}

fn column_name(i: usize) -> String {
    let mut n = i + 1;
    let mut out = String::new();
    while n > 0 {
        n -= 1;
        out.insert(0, char::from(b'A' + (n % 26) as u8));
        n /= 26;
    }
    out
}

fn caret_cell(editor: &Editor, value: &str, r: Rect, multiline: bool) -> (u16, u16) {
    let caret = value.floor_char_boundary(editor.caret);
    if multiline {
        let before = &value[..caret];
        let row = before.matches('\n').count() as u16;
        let col = before.rsplit('\n').next().unwrap_or_default().width() as u16;
        return (
            r.x + col.min(r.width.saturating_sub(1)),
            r.y + row.min(r.height.saturating_sub(1)),
        );
    }
    let start = editor.scroll_start(value, r.width);
    let col = value[start..caret].width() as u16;
    (r.x + col.min(r.width.saturating_sub(1)), r.y)
}

pub(super) fn take_left(area: &mut Rect, cols: u16) -> Rect {
    let cols = cols.min(area.width);
    let left = Rect {
        width: cols,
        ..*area
    };
    area.x += cols;
    area.width -= cols;
    left
}

pub(super) struct Cells<'a> {
    pub(super) buf: &'a mut Buffer,
    pub(super) styles: &'a SemanticStyles,
}

impl Cells<'_> {
    fn style(&self, role: Role) -> Style {
        let s = self.styles;
        match role {
            Role::Subtitle => s.secondary_style(),
            Role::Label { error: true, .. } => s.error_style(),
            Role::Label { focused: true, .. } => s.accent_bold_style(),
            Role::Label { .. } => s.muted_style(),
            Role::Value { focused: true }
            | Role::Cell { active: true, .. }
            | Role::Button { focused: true, .. } => s.nav_selection(),
            Role::Value { .. } | Role::Bar => s.composer_style(),
            Role::Hint => s.subtle_style(),
            Role::Choice { on: true, focused } => s.brand_pill_style(focused),
            Role::Button { primary: true, .. } => s.brand_pill_style(false),
            Role::Choice { .. } | Role::Button { .. } => s.keycap_style(),
            Role::Header
            | Role::Cell {
                row_header: true, ..
            } => s.table_header_style(),
            Role::Cell { .. } => s.table_row_style(false),
            Role::Row { selected: true } => s.row_selection_style(),
            Role::Row { .. } => s.primary_style(),
        }
    }
}

impl Surface for Cells<'_> {
    fn fill(&mut self, r: Rect, role: Role) {
        let style = self.style(role);
        fill_surface(self.buf, r, style);
    }

    fn text(&mut self, r: Rect, text: &str, role: Role) {
        if !r.is_empty() {
            let style = self.style(role);
            self.buf
                .set_stringn(r.x, r.y, text, usize::from(r.width), style);
        }
    }

    fn checkbox(&mut self, r: Rect, checked: bool, focused: bool) {
        self.text(
            r,
            if checked { "[x]" } else { "[ ]" },
            Role::Value { focused },
        );
    }

    fn swatch(&mut self, r: Rect, rgb: Option<[u8; 3]>) {
        if let (Some([red, green, blue]), false) = (rgb, r.is_empty()) {
            let style = Style::default().fg(ratatui::style::Color::Rgb(red, green, blue));
            self.buf
                .set_stringn(r.x, r.y, "██", usize::from(r.width), style);
        }
    }
}

/// Paint the dialog as a cell modal and record its hits.
pub fn paint_dialog_text(
    f: &mut Frame<'_>,
    area: Rect,
    styles: &SemanticStyles,
    state: &DialogState,
    editor: &Editor,
    hits: &mut HitMap<StudioHit>,
) {
    let buf = f.buffer_mut();
    apply_backdrop_scrim(buf, area, styles.tokens());
    let s = slots(state, area, Margin::new(1, 1), 0);
    let frame = FrameStyles::from_semantic(styles);
    draw_elevated_card(buf, s.card, &state.title, None, &frame);
    if let Some(pos) = paint_body(&mut Cells { buf, styles }, state, editor, &s, area, hits) {
        f.set_cursor_position(pos);
    }
}

pub(super) struct Px<'a, 'b> {
    pub(super) ctx: &'a mut DrawCtx<'b>,
    /// The region the surface covers, in cells.
    pub(super) area: Rect,
    pub(super) cell: (u16, u16),
    pub(super) p: &'a StudioPalette,
}

impl Px<'_, '_> {
    fn rect(&self, r: Rect) -> [f32; 4] {
        cell_pixels(r, self.area, self.cell)
    }

    fn draw(&mut self, r: Rect, text: &str, color: Rgba, role: UiFontRole) {
        if !r.is_empty() {
            let px = self.rect(r);
            let size = ui_font_px(self.cell, role, self.cell.1.into()) as f32;
            self.ctx
                .draw_text(&clip(text, r.width), px, size, color, Attrs::new());
        }
    }

    fn paint(&mut self, r: Rect, bg: Option<Rgba>, radius: f32, ring: Option<Rgba>) {
        if r.is_empty() {
            return;
        }
        let px = self.rect(r);
        if let Some(bg) = bg {
            self.ctx.surf.fill_rounded_rect(px, radius, bg);
        }
        if let Some(ring) = ring {
            self.ctx.surf.stroke_rounded_rect(px, 4., 1., ring);
        }
    }
}

impl Surface for Px<'_, '_> {
    fn fill(&mut self, r: Rect, role: Role) {
        let p = self.p;
        let (bg, radius, ring) = match role {
            Role::Value { focused } => {
                let ring = if focused { p.accent } else { p.border_strong };
                (Some(p.chrome_bg), 4., Some(ring))
            }
            Role::Choice { on, focused } => {
                let bg = if on { p.accent_soft } else { p.chrome_bg };
                (Some(bg), 4., (on && focused).then_some(p.accent))
            }
            Role::Cell { active, row_header } => {
                let bg = match (active, row_header) {
                    (true, _) => p.accent_soft,
                    (false, true) => p.chrome_bar,
                    _ => p.chrome_bg,
                };
                (Some(bg), 2., active.then_some(p.accent))
            }
            Role::Bar => (Some(p.chrome_bar), 0., None),
            Role::Row { selected } => (selected.then_some(p.accent_soft), 4., None),
            Role::Button { primary, focused } => {
                let bg = if primary { p.accent_soft } else { p.chrome_bg };
                (Some(bg), 5., focused.then_some(p.accent))
            }
            _ => (None, 0., None),
        };
        self.paint(r, bg, radius, ring);
    }

    fn text(&mut self, r: Rect, text: &str, role: Role) {
        use UiFontRole::{Primary, Secondary};
        let p = self.p;
        let (color, font) = match role {
            Role::Value { .. } => (p.ink, Primary),
            Role::Subtitle => (p.ink_soft, Secondary),
            Role::Label { error: true, .. } => (p.dirty_dot, Secondary),
            Role::Label { focused: true, .. }
            | Role::Choice { on: true, .. }
            | Role::Button { primary: true, .. } => (p.accent, Secondary),
            Role::Label { .. } | Role::Header => (p.muted, Secondary),
            Role::Hint => (p.subtle, Secondary),
            _ => (p.ink, Secondary),
        };
        self.draw(r, text, color, font);
    }

    fn checkbox(&mut self, r: Rect, checked: bool, focused: bool) {
        let p = self.p;
        let bx = Rect {
            width: 2.min(r.width),
            ..r
        };
        let ring = if focused { p.accent } else { p.border_strong };
        let bg = if checked { p.accent } else { p.chrome_bg };
        self.paint(bx, Some(bg), 3., Some(ring));
        if checked && !bx.is_empty() {
            let [x, y, w, h] = self.rect(bx);
            let tick = [[0.25, 0.5], [0.45, 0.7], [0.78, 0.3]].map(|[u, v]| [x + w * u, y + h * v]);
            self.ctx
                .surf
                .draw_line(tick[0], tick[1], 2., p.surface_elevated);
            self.ctx
                .surf
                .draw_line(tick[1], tick[2], 2., p.surface_elevated);
        }
    }

    fn swatch(&mut self, r: Rect, rgb: Option<[u8; 3]>) {
        match rgb {
            Some([red, green, blue]) => self.paint(r, Some([red, green, blue, 255]), 3., None),
            None => self.paint(r, None, 0., Some(self.p.hairline)),
        }
    }
}

/// Paint the dialog as a pixel card over `area` and record its hits.
/// Returns the terminal cell for the caret, which the caller shows as the cursor.
pub fn paint_dialog_pixel(
    ctx: &mut DrawCtx<'_>,
    area: Rect,
    cell: (u16, u16),
    palette: &StudioPalette,
    state: &DialogState,
    editor: &Editor,
    hits: &mut HitMap<StudioHit>,
) -> Option<(u16, u16)> {
    let s = slots(state, area, Margin::new(2, 1), 2);
    let mut g = Px {
        ctx,
        area,
        cell,
        p: palette,
    };
    let (full, card) = (g.rect(area), g.rect(s.card));
    g.ctx.surf.fill_rect(full, [0, 0, 0, 105]);
    g.ctx.surf.shadow(card, 10.);
    g.ctx
        .surf
        .fill_rounded_rect(card, 10., palette.surface_elevated);
    g.ctx
        .surf
        .stroke_rounded_rect(card, 10., 1., palette.popover_border);
    g.draw(s.title, &state.title, palette.ink, UiFontRole::Primary);
    paint_body(&mut g, state, editor, &s, area, hits)
}
