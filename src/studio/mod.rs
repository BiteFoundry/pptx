//! Shared state for the pixel and text presentation workspaces.
pub mod chrome;
pub mod filmstrip;
pub mod notes_pane;

pub mod actions;
pub mod geom;
pub mod layout;
pub mod slideshow;
pub mod text_ui;

pub use actions::{ActionId, RibbonTabId};
pub use geom::{
    EditMode, SlideViewport, SlideshowState, StudioFrameView, StudioHit, StudioUiState,
};
pub use layout::StudioLayout;

use crate::{
    audit::{plain, SlideAudit},
    ops::PathScope,
    render::{MediaCache, SlideScene},
    session::DeckSession,
};
use anyhow::{Context, Result};
use bitefoundry_media::{detect_graphics_caps_auto, TerminalImageProtocol};
use bitefoundry_pixel_ui::StudioPalette;
use bitefoundry_pptx::{
    ColorSpec, FillSpec, PlaceholderRef, PptxEdit, ShapeGeom, ShapeKind, ShapeNode, SlideSize,
    TableCell, TableData, TableRow, TextBody, TextParagraph, TextRun, TextStyle, Transform2D,
};
use bitefoundry_runtime::sanitize_terminal_inline;
use bitefoundry_theme::{builtin_theme, editorial_dark, SemanticStyles};
use bitefoundry_tui_chrome::{ConfirmSpec, Editor, PaletteState, ToastQueue};
use bitefoundry_tui_mouse::HitMap;
use unicode_width::UnicodeWidthStr;

pub const SLOT_TOP: usize = 0;
pub const SLOT_LEFT: usize = 1;
pub const SLOT_CANVAS: usize = 2;
pub const SLOT_NOTES: usize = 3;
pub const SLOT_STATUS: usize = 4;
pub const SLOT_KITTY_BASES: [u32; 5] = [15000, 15200, 4300, 15400, 15600];

pub struct StudioFonts {
    pub fonts: cosmic_text::FontSystem,
    pub swash: cosmic_text::SwashCache,
}

struct InlineTarget {
    slide_id: u32,
    action: ActionId,
    original: TextBody,
}

impl Default for StudioFonts {
    fn default() -> Self {
        Self {
            fonts: cosmic_text::FontSystem::new(),
            swash: cosmic_text::SwashCache::new(),
        }
    }
}

pub struct StudioApp {
    pub session: DeckSession,
    pub deck_epoch: u64,
    pub dirty: bool,
    pub ui: StudioUiState,
    pub text_ui: bool,
    pub quit: bool,
    pub toasts: ToastQueue,
    pub hits: HitMap<StudioHit>,
    pub editor: Editor,
    pub draft: String,
    pub fonts: StudioFonts,
    pub media: MediaCache,
    pub layout: StudioLayout,
    pub viewport: SlideViewport,
    pub protocol: TerminalImageProtocol,
    scene: Option<(u64, u32, SlideScene)>,
    // Steps from the saved revision. A new edit after undo can discard that revision.
    save_offset: Option<isize>,
    pending_confirm: Option<ActionId>,
    inline_target: Option<InlineTarget>,
}

impl StudioApp {
    pub fn new(session: DeckSession, ko: bool, text_ui: bool) -> Self {
        let selected_slide_id = session.deck().slides().first().map_or(0, |s| s.slide_id);
        Self {
            session,
            deck_epoch: 0,
            dirty: false,
            ui: StudioUiState {
                ko,
                selected_slide_id,
                ..Default::default()
            },
            text_ui,
            quit: false,
            toasts: ToastQueue::new(),
            hits: HitMap::new(),
            editor: Editor::new(ko),
            draft: String::new(),
            fonts: StudioFonts::default(),
            media: MediaCache::new(),
            layout: StudioLayout::default(),
            viewport: SlideViewport::default(),
            protocol: detect_graphics_caps_auto().protocol,
            scene: None,
            save_offset: Some(0),
            pending_confirm: None,
            inline_target: None,
        }
    }

    pub fn blank(ko: bool, text_ui: bool) -> Result<Self> {
        Ok(Self::new(DeckSession::blank()?, ko, text_ui))
    }

    pub fn styles(&self) -> SemanticStyles {
        SemanticStyles::new(if self.ui.dark {
            editorial_dark()
        } else {
            builtin_theme("editorial-light").expect("built-in light theme")
        })
    }

    pub fn palette(&self) -> StudioPalette {
        StudioPalette::from_semantic(&self.styles(), self.ui.dark)
    }

    pub fn current_slide_id(&self) -> Option<u32> {
        self.session
            .deck()
            .slides()
            .get(self.current_slide_index())
            .map(|s| s.slide_id)
    }

    pub fn current_slide_index(&self) -> usize {
        let slides = self.session.deck().slides();
        if let Some(show) = &self.ui.slideshow {
            return show.slide_index.min(slides.len().saturating_sub(1));
        }
        slides
            .iter()
            .position(|s| s.slide_id == self.ui.selected_slide_id)
            .unwrap_or(0)
    }

    pub fn select_slide(&mut self, slide_id: u32) {
        if let Some(slide) = self
            .session
            .deck()
            .slides()
            .iter()
            .find(|s| s.slide_id == slide_id)
        {
            self.select_slide_by_index(slide.index);
        }
    }

    pub fn select_slide_by_index(&mut self, idx: usize) {
        if let Some(slide) = self.session.deck().slides().get(idx) {
            if self.pending_confirm == Some(ActionId::DeleteSlide)
                && self.ui.selected_slide_id != slide.slide_id
            {
                self.pending_confirm = None;
                self.ui.edit_mode = EditMode::Normal;
            }
            self.ui.selected_slide_id = slide.slide_id;
            self.ui.selected_shape_id = None;
            if let Some(show) = &mut self.ui.slideshow {
                show.slide_index = idx;
                show.overlay_dirty = true;
            }
        }
    }

    pub fn active_notes_text(&self) -> String {
        self.current_slide_id()
            .and_then(|id| self.session.deck().notes(id).ok().flatten())
            .map_or_else(String::new, |n| plain(&n.body))
    }

    pub fn deck_title(&self) -> String {
        let title = self
            .session
            .path()
            .and_then(|p| p.file_name())
            .map(|name| name.to_string_lossy())
            .unwrap_or_default();
        let title = sanitize_terminal_inline(&title);
        if title.width() > 0 {
            title.into_owned()
        } else {
            ActionId::NewDeck.label(self.ui.ko).into()
        }
    }

    pub fn frame_view(&self) -> StudioFrameView<'_> {
        let deck = self.session.deck();
        let active_slide_index = self.current_slide_index();
        let styles = self.styles();
        StudioFrameView {
            deck,
            deck_epoch: self.deck_epoch,
            deck_title: self.deck_title(),
            dirty: self.dirty,
            ui: &self.ui,
            layout: self.layout,
            viewport: self.viewport,
            editor: &self.editor,
            draft: &self.draft,
            palette: StudioPalette::from_semantic(&styles, self.ui.dark),
            styles,
            text_ui: self.text_ui,
            cell_px: self.ui.last_cell_px,
            active_notes: self.active_notes_text(),
            active_slide_index,
            active_layout_name: deck
                .slides()
                .get(active_slide_index)
                .and_then(|s| s.layout_name.clone())
                .unwrap_or_default(),
        }
    }

    pub fn ensure_scene(&mut self, slide_id: u32) -> Result<&SlideScene> {
        if self
            .scene
            .as_ref()
            .is_none_or(|(epoch, id, _)| (*epoch, *id) != (self.deck_epoch, slide_id))
        {
            let scene = SlideScene::build(self.session.deck(), slide_id, &mut self.fonts.fonts)?;
            self.scene = Some((self.deck_epoch, slide_id, scene));
        }
        Ok(&self.scene.as_ref().unwrap().2)
    }

    fn deck_changed(&mut self, save_offset: Option<isize>) {
        self.deck_epoch += 1;
        self.scene = None;
        self.save_offset = save_offset;
        self.dirty = save_offset != Some(0);
        self.ui.selected_slide_id = self.current_slide_id().unwrap_or(0);
        self.ui.selected_shape_id = None;
        self.ui.filmstrip_scroll = self
            .ui
            .filmstrip_scroll
            .min(self.session.deck().slides().len().saturating_sub(1));
    }

    pub fn apply_deck_edits(&mut self, edits: &[PptxEdit], toast_msg: Option<&str>) -> Result<()> {
        if self.session.apply_edits(edits, &Default::default())? {
            self.deck_changed(self.save_offset.filter(|n| *n >= 0).map(|n| n + 1));
            if let Some(msg) = toast_msg {
                self.toasts.success(msg);
            }
        }
        Ok(())
    }

    fn replace_session(&mut self, session: DeckSession) {
        self.session = session;
        self.ui.slideshow = None;
        self.ui.filmstrip_scroll = 0;
        self.ui.selected_slide_id = 0;
        self.deck_changed(Some(0));
        self.cancel_inline_edit();
    }

    pub fn start_slideshow(&mut self, from_current: bool) {
        let slides = self.session.deck().slides();
        let start = if from_current {
            self.current_slide_index()
        } else {
            0
        };
        let Some(slide) = slides[start..].iter().find(|s| !s.hidden) else {
            self.toasts.info(if self.ui.ko {
                "표시할 슬라이드가 없습니다"
            } else {
                "No visible slides"
            });
            return;
        };
        self.ui.slideshow = Some(SlideshowState {
            slide_index: slide.index,
            ..Default::default()
        });
    }

    pub fn exit_slideshow(&mut self) {
        if let Some(show) = self.ui.slideshow.take() {
            self.select_slide_by_index(show.slide_index);
        }
    }

    pub fn perform_action(&mut self, action: ActionId) {
        if let Err(err) = self.execute(action, false) {
            self.toasts.error(err.to_string());
        }
    }

    /// Resolve the current Confirm modal from either a key or a mouse hit.
    pub fn confirm_action(&mut self, yes: bool) {
        if !matches!(self.ui.edit_mode, EditMode::Confirm(_)) {
            return;
        }
        self.ui.edit_mode = EditMode::Normal;
        if let Some(action) = self.pending_confirm.take().filter(|_| yes) {
            if let Err(err) = self.execute(action, true) {
                self.toasts.error(err.to_string());
            }
        }
    }

    fn execute(&mut self, action: ActionId, confirmed: bool) -> Result<()> {
        use ActionId::*;
        let ko = self.ui.ko;
        if matches!(self.ui.edit_mode, EditMode::Palette(_)) {
            self.ui.edit_mode = EditMode::Normal;
        }
        let deck = self.session.deck();
        let slides = deck.slides();
        let idx = self.current_slide_index();
        let current = || slides.get(idx).context("No slide selected");
        if !confirmed {
            let prompt = match action {
                NewDeck | OpenDeck | Quit if self.dirty => Some(if ko {
                    "저장하지 않은 변경 내용을 버리시겠습니까?"
                } else {
                    "Discard unsaved changes?"
                }),
                DeleteSlide => {
                    let id = current()?.slide_id;
                    let has_content = !deck.shapes(id)?.is_empty()
                        || deck
                            .notes(id)?
                            .is_some_and(|n| !plain(&n.body).trim().is_empty())
                        || !deck.comments(id)?.is_empty();
                    has_content.then_some(if ko {
                        "슬라이드와 내용을 삭제하시겠습니까?"
                    } else {
                        "Delete this slide and its contents?"
                    })
                }
                _ => None,
            };
            if let Some(prompt) = prompt {
                self.pending_confirm = Some(action);
                self.ui.edit_mode =
                    EditMode::Confirm(ConfirmSpec::standard(action.label(ko), prompt));
                return Ok(());
            }
        }
        match action {
            NewDeck => self.replace_session(DeckSession::blank()?),
            OpenDeck => self.begin_input(EditMode::OpenPath, String::new()),
            Save if self.session.path().is_some() => {
                self.session.save(Default::default())?;
                self.saved();
            }
            Save | SaveAs => self.begin_input(EditMode::SaveAs, String::new()),
            Quit => self.quit = true,
            Undo | Redo => {
                let changed = if action == Undo {
                    self.session.undo()?
                } else {
                    self.session.redo()?
                };
                if changed {
                    let step = if action == Undo { -1 } else { 1 };
                    self.deck_changed(self.save_offset.map(|n| n + step));
                }
            }
            NewSlide | DuplicateSlide => {
                let index = (idx + 1).min(slides.len());
                let edit = if action == NewSlide {
                    let layout = deck
                        .layouts()
                        .iter()
                        .find(|l| l.kind.as_deref() == Some("blank"))
                        .or_else(|| deck.layouts().first())
                        .context("Deck has no layout")?;
                    PptxEdit::AddSlide {
                        index,
                        layout_part: layout.part_path.clone(),
                    }
                } else {
                    PptxEdit::DuplicateSlide {
                        slide_id: current()?.slide_id,
                        index,
                    }
                };
                self.apply_deck_edits(&[edit], None)?;
                self.select_slide_by_index(index);
            }
            DeleteSlide => {
                self.apply_deck_edits(
                    &[PptxEdit::DeleteSlide {
                        slide_id: current()?.slide_id,
                    }],
                    None,
                )?;
                self.select_slide_by_index(
                    idx.min(self.session.deck().slides().len().saturating_sub(1)),
                );
            }
            ToggleSlideHidden => {
                let slide = current()?;
                self.apply_deck_edits(
                    &[PptxEdit::SetSlideHidden {
                        slide_id: slide.slide_id,
                        hidden: !slide.hidden,
                    }],
                    None,
                )?;
            }
            MoveSlideUp | MoveSlideDown => {
                let slide_id = current()?.slide_id;
                let index = if action == MoveSlideUp {
                    idx.saturating_sub(1)
                } else {
                    (idx + 1).min(slides.len() - 1)
                };
                if index != idx {
                    self.apply_deck_edits(&[PptxEdit::ReorderSlide { slide_id, index }], None)?;
                }
            }
            EditTitle | EditBody | EditNotes => self.begin_inline(current()?.slide_id, action)?,
            InsertTextBox | InsertRect | InsertRoundRect | InsertEllipse | InsertTable => {
                let slide_id = current()?.slide_id;
                let edit = insert(slide_id, &deck.summary().slide_size, action, ko);
                self.apply_deck_edits(&[edit], None)?;
                self.ui.selected_shape_id =
                    self.session.deck().shapes(slide_id)?.last().map(|s| s.id);
                if action == InsertTextBox {
                    self.begin_inline(slide_id, InsertTextBox)?;
                }
            }
            CycleLayout => {
                let slide = current()?;
                let layouts = deck.layouts();
                let next = layouts
                    .iter()
                    .position(|l| Some(&l.part_path) == slide.layout_part.as_ref())
                    .map_or(0, |i| (i + 1) % layouts.len());
                let layout = layouts.get(next).context("Deck has no layout")?;
                self.apply_deck_edits(
                    &[PptxEdit::SetSlideLayout {
                        slide_id: slide.slide_id,
                        layout_part: layout.part_path.clone(),
                    }],
                    None,
                )?;
            }
            BgLight | BgDark | BgAccent => {
                let fill = match action {
                    BgLight => solid([255, 255, 255]),
                    BgDark => solid([25, 33, 48]),
                    _ => accent(),
                };
                self.apply_deck_edits(
                    &[PptxEdit::SetSlideBackground {
                        slide_id: current()?.slide_id,
                        fill,
                    }],
                    None,
                )?;
            }
            ToggleTheme => self.ui.dark = !self.ui.dark,
            PlayFromStart | PlayFromCurrent => self.start_slideshow(action == PlayFromCurrent),
            TogglePresenterHud => {
                if self.ui.slideshow.is_none() {
                    self.start_slideshow(true);
                }
                if let Some(show) = &mut self.ui.slideshow {
                    show.presenter_hud = !show.presenter_hud;
                    show.overlay_dirty = true;
                }
            }
            QuickAuditToast => {
                let s = SlideAudit::run(deck)?.summary;
                self.toasts.info(if ko {
                    format!(
                        "슬라이드 {}장 · 경고 {}개 · 정보 {}개",
                        s.slides, s.warnings, s.info
                    )
                } else {
                    format!(
                        "{} slides · {} warnings · {} info",
                        s.slides, s.warnings, s.info
                    )
                });
            }
            ToggleFilmstrip => self.ui.filmstrip_open = !self.ui.filmstrip_open,
            ToggleNotes => {
                self.ui.notes_open = true;
                self.ui.notes_focused = !self.ui.notes_focused;
            }
            ToggleNotesPane => {
                self.ui.notes_open = !self.ui.notes_open;
                self.ui.notes_focused = false;
            }
            ToggleTextUi => self.text_ui = !self.text_ui,
            ZoomIn | ZoomOut | ZoomFit => {
                self.ui.zoom_fit = action == ZoomFit;
                self.ui.zoom = match action {
                    ZoomIn => self.ui.zoom + 0.1,
                    ZoomOut => (self.ui.zoom - 0.1).max(0.1),
                    _ => 1.,
                };
            }
            ToggleLang => {
                self.editor.flush();
                self.ui.ko = !ko;
                self.editor.hangul = !ko;
            }
            OpenPalette => {
                self.ui.edit_mode = EditMode::Palette(PaletteState::new(
                    action.label(ko),
                    actions::palette_entries(ko),
                ))
            }
            OpenHelp => self.ui.edit_mode = EditMode::Help,
        }
        Ok(())
    }

    fn saved(&mut self) {
        self.dirty = false;
        self.save_offset = Some(0);
        self.toasts.success(if self.ui.ko {
            "저장했습니다"
        } else {
            "Saved"
        });
    }

    fn begin_input(&mut self, mode: EditMode, draft: String) {
        self.editor = Editor::new(self.ui.ko);
        self.editor.caret = draft.len();
        self.draft = draft;
        self.ui.edit_mode = mode;
    }

    fn begin_inline(&mut self, slide_id: u32, action: ActionId) -> Result<()> {
        use ActionId::*;
        let deck = self.session.deck();
        let is_notes = action == EditNotes;
        let (shape_id, original) = if is_notes {
            let notes = deck.notes(slide_id)?.map(|n| n.body).unwrap_or_default();
            self.ui.notes_open = true;
            self.ui.notes_focused = true;
            (None, notes)
        } else {
            let shapes = deck.shapes(slide_id)?;
            let shape = shapes.into_iter().find(|s| {
                if action == InsertTextBox {
                    return Some(s.id) == self.ui.selected_shape_id;
                }
                matches!(s.kind, ShapeKind::Shape { .. })
                    && s.placeholder.as_ref().is_some_and(|p| match action {
                        EditTitle => matches!(p.kind.as_str(), "title" | "ctrTitle"),
                        _ => matches!(p.kind.as_str(), "body" | "obj" | "subTitle"),
                    })
            });
            match shape {
                Some(ShapeNode {
                    id,
                    kind: ShapeKind::Shape { text, .. },
                    ..
                }) => (Some(id), *text.unwrap_or_default()),
                _ => (None, TextBody::default()),
            }
        };
        self.ui.selected_shape_id = shape_id;
        let draft = plain(&original);
        self.inline_target = Some(InlineTarget {
            slide_id,
            action,
            original,
        });
        self.begin_input(
            EditMode::InlineText {
                shape_id,
                is_notes,
                label: action.label(self.ui.ko).into(),
            },
            draft,
        );
        Ok(())
    }

    /// Submit an inline field or a file path. Keep the draft on a failed edit.
    pub fn commit_inline_edit(&mut self) {
        self.editor.flush();
        if let Err(err) = self.submit_input() {
            self.toasts.error(err.to_string());
        } else {
            self.cancel_inline_edit();
        }
    }

    fn submit_input(&mut self) -> Result<()> {
        match self.ui.edit_mode {
            EditMode::OpenPath | EditMode::SaveAs => {
                let path = PathScope::default().resolve(&self.draft)?;
                if matches!(self.ui.edit_mode, EditMode::OpenPath) {
                    self.replace_session(DeckSession::open(path)?);
                } else {
                    self.session.save_as(path, Default::default())?;
                    self.saved();
                }
            }
            EditMode::InlineText {
                shape_id, is_notes, ..
            } => {
                let target = self
                    .inline_target
                    .as_ref()
                    .context("Missing inline edit target")?;
                if self.draft == plain(&target.original) {
                    return Ok(());
                }
                let (slide_id, action) = (target.slide_id, target.action);
                let mut text = text_body(&self.draft, action == ActionId::EditTitle);
                text.props = target.original.props.clone();
                // Preserve untouched runs and use the paragraph's first style for rewritten text.
                for (p, old) in text.paragraphs.iter_mut().zip(&target.original.paragraphs) {
                    if old.runs.iter().map(|r| r.text.as_str()).collect::<String>()
                        == p.runs[0].text
                    {
                        p.clone_from(old);
                    } else {
                        p.level = old.level;
                        p.style.clone_from(&old.style);
                        if let Some(first) = old.runs.first() {
                            p.runs[0].style.clone_from(&first.style);
                        }
                    }
                }
                let edit = if is_notes {
                    if self.draft.is_empty() {
                        PptxEdit::ClearNotes { slide_id }
                    } else {
                        PptxEdit::SetNotes {
                            slide_id,
                            body: text,
                        }
                    }
                } else if let Some(shape_id) = shape_id {
                    PptxEdit::SetText {
                        slide_id,
                        shape_id,
                        text,
                    }
                } else {
                    let size = &self.session.deck().summary().slide_size;
                    add_shape(slide_id, size, action, Some(text))
                };
                self.apply_deck_edits(&[edit], None)?;
            }
            _ => {}
        }
        Ok(())
    }

    pub fn cancel_inline_edit(&mut self) {
        self.editor = Editor::new(self.ui.ko);
        self.draft.clear();
        self.inline_target = None;
        self.pending_confirm = None;
        self.ui.edit_mode = EditMode::Normal;
    }
}

fn solid(rgb: [u8; 3]) -> FillSpec {
    FillSpec::Solid(ColorSpec::Srgb(rgb, vec![]))
}

fn accent() -> FillSpec {
    FillSpec::Solid(ColorSpec::Scheme("accent1".into(), vec![]))
}

fn text_body(text: &str, title: bool) -> TextBody {
    let paragraphs = text
        .split('\n')
        .map(|line| TextParagraph {
            runs: vec![TextRun {
                text: line.into(),
                style: TextStyle {
                    size_100pt: Some(if title { 3600 } else { 2000 }),
                    ..Default::default()
                },
                ..Default::default()
            }],
            ..Default::default()
        })
        .collect();
    TextBody {
        paragraphs,
        ..Default::default()
    }
}

fn placement(size: &SlideSize, action: ActionId) -> Transform2D {
    use ActionId::*;
    // Percentage bounds keep initial objects inside custom slide sizes.
    let (x, y, w, h) = match action {
        EditTitle => (5, 5, 90, 18),
        EditBody => (5, 25, 90, 65),
        InsertTable => (15, 30, 70, 40),
        InsertTextBox => (25, 40, 50, 20),
        _ => (35, 35, 30, 30),
    };
    Transform2D {
        off_x: size.cx_emu * x / 100,
        off_y: size.cy_emu * y / 100,
        ext_cx: size.cx_emu * w / 100,
        ext_cy: size.cy_emu * h / 100,
        ..Default::default()
    }
}

fn add_shape(
    slide_id: u32,
    size: &SlideSize,
    action: ActionId,
    text: Option<TextBody>,
) -> PptxEdit {
    use ActionId::*;
    let preset = match action {
        InsertEllipse => "ellipse",
        InsertRoundRect => "roundRect",
        _ => "rect",
    };
    let placeholder = match action {
        EditTitle => Some(PlaceholderRef {
            kind: "title".into(),
            idx: Some(0),
        }),
        EditBody => Some(PlaceholderRef {
            kind: "body".into(),
            idx: Some(1),
        }),
        _ => None,
    };
    let shape = ShapeNode {
        id: 0,
        name: action.label(false).into(),
        alt_title: None,
        alt_desc: None,
        placeholder,
        raw_xfrm: Some(placement(size, action)),
        effective_xfrm: None,
        xml_span: Default::default(),
        kind: ShapeKind::Shape {
            geom: Some(ShapeGeom::Preset {
                name: preset.into(),
                av_lst: vec![],
            }),
            fill: if text.is_some() {
                FillSpec::None
            } else {
                accent()
            },
            line: None,
            shadow: None,
            text: text.map(Box::new),
        },
    };
    PptxEdit::AddShape {
        slide_id,
        shape: Box::new(shape),
    }
}

fn insert(slide_id: u32, size: &SlideSize, action: ActionId, ko: bool) -> PptxEdit {
    if action != ActionId::InsertTable {
        let text = (action == ActionId::InsertTextBox).then(|| text_body(action.label(ko), false));
        return add_shape(slide_id, size, action, text);
    }
    let xfrm = placement(size, action);
    let rows = (0..3)
        .map(|row| {
            let fill = solid(match row {
                0 => [181, 206, 244],
                1 => [230, 238, 248],
                _ => [211, 225, 244],
            });
            let cell = TableCell {
                grid_span: 1,
                row_span: 1,
                h_merge: false,
                v_merge: false,
                text: text_body("", false),
                fill,
                borders: Default::default(),
            };
            TableRow {
                height_emu: xfrm.ext_cy / 3,
                cells: vec![cell; 3],
            }
        })
        .collect();
    let table = TableData {
        rows,
        cols_emu: vec![xfrm.ext_cx / 3; 3],
        first_row: true,
        ..Default::default()
    };
    PptxEdit::SetTable {
        slide_id,
        shape_id: None,
        xfrm: Some(xfrm),
        table,
    }
}

#[cfg(test)]
mod tests {
    use super::{ActionId::*, *};

    #[test]
    fn studio_lifecycle() -> Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        let first = app.current_slide_id().unwrap();
        app.perform_action(NewSlide);
        assert_eq!(app.current_slide_index(), 1);
        let id = app.current_slide_id().unwrap();
        assert_ne!(first, id);
        assert!(app.ensure_scene(id)?.hit_bounds.is_empty());
        let epoch = app.deck_epoch;
        app.perform_action(EditTitle);
        assert!(matches!(
            app.ui.edit_mode,
            EditMode::InlineText {
                is_notes: false,
                ..
            }
        ));
        app.draft = "첫 발표".into();
        app.commit_inline_edit();
        assert_eq!(
            app.session.deck().slides()[1].title.as_deref(),
            Some("첫 발표")
        );
        assert_eq!(app.deck_epoch, epoch + 1);
        assert!(app.dirty);
        assert!(!app.ensure_scene(id)?.hit_bounds.is_empty());
        app.perform_action(EditTitle);
        app.commit_inline_edit();
        assert_eq!(app.deck_epoch, epoch + 1);

        app.perform_action(EditNotes);
        app.draft = "Line 1\nLine 2".into();
        app.commit_inline_edit();
        assert_eq!(app.frame_view().active_notes, "Line 1\nLine 2");
        app.perform_action(Undo);
        assert!(app.active_notes_text().is_empty());
        app.perform_action(Redo);
        assert_eq!(app.active_notes_text(), "Line 1\nLine 2");
        app.perform_action(PlayFromStart);
        assert!(!app.ui.slideshow.as_ref().unwrap().presenter_hud);
        assert_eq!(app.current_slide_id(), Some(first));
        app.perform_action(TogglePresenterHud);
        assert!(app.ui.slideshow.as_ref().unwrap().presenter_hud);
        app.exit_slideshow();
        assert!(app.ui.slideshow.is_none());
        app.perform_action(ToggleTextUi);
        assert!(app.text_ui);
        app.perform_action(QuickAuditToast);
        assert!(app.toasts.current().unwrap().message.contains("warnings"));
        Ok(())
    }

    #[test]
    fn edit_insert_reorder_and_confirm() -> Result<()> {
        let mut app = StudioApp::blank(true, true)?;
        let id = app.current_slide_id().unwrap();
        app.perform_action(EditTitle);
        app.cancel_inline_edit();
        assert!(!app.dirty);
        for action in [EditTitle, EditBody] {
            app.perform_action(action);
            app.draft = action.label(true).into();
            app.commit_inline_edit();
            app.perform_action(action);
            assert_eq!(app.draft, action.label(true));
            app.draft.push('!');
            app.commit_inline_edit();
        }
        for action in [
            InsertTextBox,
            InsertRect,
            InsertRoundRect,
            InsertEllipse,
            InsertTable,
        ] {
            app.perform_action(action);
            if action == InsertTextBox {
                app.draft = "caption".into();
                app.commit_inline_edit();
            }
            assert!(
                app.toasts.is_empty(),
                "{action:?}: {:?}",
                app.toasts.current()
            );
        }
        assert_eq!(app.session.deck().shapes(id)?.len(), 7);
        assert_eq!(app.session.deck().tables(id)?[0].1.rows.len(), 3);
        let layout = app.frame_view().active_layout_name;
        app.perform_action(CycleLayout);
        assert_ne!(layout, app.frame_view().active_layout_name);
        for action in [BgLight, BgDark, BgAccent, DuplicateSlide, MoveSlideUp] {
            app.perform_action(action);
            assert!(
                app.toasts.is_empty(),
                "{action:?}: {:?}",
                app.toasts.current()
            );
        }
        assert_eq!(app.current_slide_index(), 0);
        assert_ne!(app.current_slide_id(), Some(id));
        app.perform_action(MoveSlideDown);
        assert_eq!(app.current_slide_index(), 1);
        app.perform_action(ToggleSlideHidden);
        assert!(app.session.deck().slides()[1].hidden);
        app.perform_action(DeleteSlide);
        assert!(matches!(app.ui.edit_mode, EditMode::Confirm(_)));
        app.select_slide(id);
        app.confirm_action(true);
        assert_eq!(app.session.deck().slides().len(), 2);
        app.select_slide_by_index(1);
        app.perform_action(DeleteSlide);
        app.confirm_action(false);
        assert_eq!(app.session.deck().slides().len(), 2);
        app.perform_action(DeleteSlide);
        app.confirm_action(true);
        assert_eq!(app.session.deck().slides().len(), 1);
        assert_eq!(app.current_slide_id(), Some(id));
        Ok(())
    }

    #[test]
    fn save_open_and_discard() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("자료.pptx");
        let mut app = StudioApp::blank(false, false)?;
        app.perform_action(NewSlide);
        app.perform_action(Save);
        assert!(matches!(app.ui.edit_mode, EditMode::SaveAs));
        app.draft = file.display().to_string();
        app.commit_inline_edit();
        assert_eq!(app.deck_title(), "자료.pptx");
        assert!(!app.dirty);
        app.perform_action(NewSlide);
        app.perform_action(Save);
        assert!(!app.dirty);
        app.perform_action(Undo);
        assert!(app.dirty);
        app.perform_action(Redo);
        assert!(!app.dirty);
        app.perform_action(NewDeck);
        assert_eq!(app.session.deck().slides().len(), 1);
        app.perform_action(OpenDeck);
        app.draft = file.display().to_string();
        app.commit_inline_edit();
        assert_eq!(app.session.deck().slides().len(), 3);
        app.perform_action(DeleteSlide);
        assert_eq!(app.session.deck().slides().len(), 2);
        app.perform_action(SaveAs);
        let existing = dir.path().join("existing.pptx");
        std::fs::write(&existing, b"original")?;
        app.draft = existing.display().to_string();
        app.commit_inline_edit();
        assert_eq!(std::fs::read(&existing)?, b"original");
        assert_eq!(app.draft, existing.display().to_string());
        assert!(matches!(app.ui.edit_mode, EditMode::SaveAs));
        app.cancel_inline_edit();
        app.perform_action(Quit);
        assert!(!app.quit);
        app.confirm_action(true);
        assert!(app.quit);
        Ok(())
    }

    #[test]
    fn palette_and_view_actions() -> Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        app.perform_action(ToggleLang);
        app.perform_action(ToggleTheme);
        assert!(app.editor.hangul && app.frame_view().styles.tokens().is_light);
        app.perform_action(OpenPalette);
        let EditMode::Palette(palette) = &app.ui.edit_mode else {
            panic!("palette expected")
        };
        assert_eq!(palette.entries.len(), 40);
        let tabs = RibbonTabId::ALL.into_iter().flat_map(actions::tab_actions);
        for (index, a) in tabs.enumerate() {
            assert_eq!(actions::meta(a.id), &actions::ACTIONS[index]);
            assert_eq!(palette.entries[index].label, a.label(true));
        }
        app.perform_action(ToggleFilmstrip);
        assert!(!app.ui.filmstrip_open && matches!(app.ui.edit_mode, EditMode::Normal));
        app.perform_action(ToggleNotesPane);
        assert!(!app.ui.notes_open);
        app.perform_action(ToggleNotes);
        assert!(app.ui.notes_open && app.ui.notes_focused);
        app.perform_action(ZoomIn);
        assert!(!app.ui.zoom_fit && app.ui.zoom > 1.);
        app.perform_action(ZoomOut);
        assert_eq!(app.ui.zoom, 1.);
        app.perform_action(ZoomFit);
        assert!(app.ui.zoom_fit);
        app.perform_action(PlayFromCurrent);
        assert!(!app.ui.slideshow.as_ref().unwrap().presenter_hud);
        app.exit_slideshow();
        app.perform_action(OpenHelp);
        assert!(matches!(app.ui.edit_mode, EditMode::Help));
        Ok(())
    }
}
