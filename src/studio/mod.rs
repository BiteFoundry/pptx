//! Shared state for the pixel and text presentation workspaces.
pub mod chrome;
pub mod clipboard;
pub mod filmstrip;
pub mod notes_pane;

pub mod actions;
pub mod audit_drawer;
pub mod canvas_edit;
pub mod export_dialog;
pub mod format_drawer;
pub mod geom;
pub mod icons;
pub mod input;
pub mod layout;
pub mod popovers;
pub mod review_drawer;
pub mod slideshow;
pub mod text_ui;

pub use actions::{ActionId, RibbonTabId};
pub use geom::{
    ColorTarget, DirectManipState, DragKind, DrawerKind, EditMode, ExportDialogState,
    InPlaceTextDraft, ResizeHandle, RibbonPopover, RightDrawerState, SlideViewport, SlideshowState,
    SnapGuide, StudioFrameView, StudioHit, StudioUiState,
};
pub use layout::StudioLayout;

use crate::{
    audit::{plain, SlideAudit},
    cli::{ProtocolArg, UiFlags},
    ops::PathScope,
    render::{MediaCache, SlideScene},
    session::DeckSession,
};
use anyhow::{Context, Result};
use bitefoundry_media::{
    detect_graphics_caps_auto, probe_terminal_graphics_caps_with_passthrough,
    refresh_cell_pixel_size_with_passthrough, PixelLayerTracker, TerminalImageProtocol,
};
use bitefoundry_pixel_ui::{DrawCtx, PixelCompositor, RegionSpec, StudioPalette};
use bitefoundry_pptx::{
    ColorSpec, FillSpec, PlaceholderRef, PptxEdit, ShapeGeom, ShapeKind, ShapeNode, SlideSize,
    TableCell, TableData, TableRow, TextBody, TextParagraph, TextRun, TextStyle, Transform2D,
};
use bitefoundry_runtime::sanitize_terminal_inline;
use bitefoundry_theme::{builtin_theme, editorial_dark, SemanticStyles};
use bitefoundry_tui_chrome::{
    is_safe_terminal_area, refresh_cell_px_paused, ConfirmSpec, Editor, EventReader, FramePacer,
    PaletteState, SyncGuard, TerminalGuard, TerminalOptions, ToastQueue,
};
use bitefoundry_tui_mouse::{ClickTracker, HitMap};
use input::InputOutcome;
use ratatui::{
    backend::CrosstermBackend,
    crossterm::{event::Event, terminal},
    layout::Rect,
    Terminal, Viewport,
};
use std::{
    io::{self, Write},
    path::Path,
    sync::mpsc::RecvTimeoutError,
    time::{Duration, Instant},
};
use unicode_width::UnicodeWidthStr;

pub const SLOT_TOP: usize = 0;
pub const SLOT_LEFT: usize = 1;
pub const SLOT_CANVAS: usize = 2;
pub const SLOT_NOTES: usize = 3;
pub const SLOT_STATUS: usize = 4;
pub const SLOT_RIGHT_DRAWER: usize = 5;
pub const SLOT_KITTY_BASES: [u32; 6] = [15000, 15200, 4300, 15400, 15600, 15800];
pub type StudioCompositor = PixelCompositor<{ SLOT_KITTY_BASES.len() }>;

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
    pub right_drawer: Option<RightDrawerState>,
    pub manip: DirectManipState,
    pub text_ui: bool,
    pub quit: bool,
    pub toasts: ToastQueue,
    pub hits: HitMap<StudioHit>,
    pub editor: Editor,
    pub draft: String,
    pub fonts: StudioFonts,
    pub media: MediaCache,
    pub thumbs: filmstrip::ThumbnailCache,
    clicks: ClickTracker,
    scope: PathScope,
    read_only: bool,
    pub layout: StudioLayout,
    pub viewport: SlideViewport,
    pub protocol: TerminalImageProtocol,
    scene: Option<(u64, u32, SlideScene)>,
    // Steps from the saved revision. A new edit after undo can discard that revision.
    save_offset: Option<isize>,
    pending_confirm: Option<ActionId>,
    inline_target: Option<InlineTarget>,
}

// Expand at the borrow site so the view can coexist with mutable painters,
// caches and the hit map without cloning the deck or moving the font system.
macro_rules! frame_view {
    ($app:ident) => {{
        let deck = $app.session.deck();
        let active_slide_index = $app.current_slide_index();
        let slide = deck.slides().get(active_slide_index);
        let styles = $app.styles();
        StudioFrameView {
            deck,
            deck_epoch: $app.deck_epoch,
            can_undo: $app.session.can_undo(),
            can_redo: $app.session.can_redo(),
            protocol: $app.protocol,
            toast: $app
                .toasts
                .current()
                .map(|t| (sanitize_terminal_inline(&t.message).into_owned(), t.level)),
            preedit: $app.preedit(),
            scene: $app
                .scene
                .as_ref()
                .filter(|(epoch, id, _)| {
                    *epoch == $app.deck_epoch && slide.is_some_and(|s| s.slide_id == *id)
                })
                .map(|(_, _, scene)| scene),
            deck_title: $app.deck_title(),
            dirty: $app.dirty,
            ui: &$app.ui,
            right_drawer: $app.right_drawer.as_ref(),
            manip: &$app.manip,
            layout: $app.layout,
            viewport: $app.viewport,
            editor: &$app.editor,
            draft: &$app.draft,
            palette: StudioPalette::from_semantic(&styles, $app.ui.dark),
            styles,
            text_ui: $app.text_ui,
            cell_px: $app.ui.last_cell_px,
            active_notes: $app.active_notes_text(),
            active_slide_index,
            active_layout_name: slide
                .and_then(|s| s.layout_name.clone())
                .unwrap_or_default(),
        }
    }};
}

impl StudioApp {
    pub fn new(session: DeckSession, ko: bool, text_ui: bool) -> Self {
        let selected_slide_id = session.deck().slides().first().map_or(0, |s| s.slide_id);
        Self {
            session,
            deck_epoch: 0,
            dirty: false,
            right_drawer: None,
            manip: Default::default(),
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
            thumbs: filmstrip::ThumbnailCache::new(),
            clicks: ClickTracker::new(),
            scope: PathScope::default(),
            read_only: false,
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
        let base = if self.ui.dark {
            editorial_dark()
        } else {
            builtin_theme("editorial-light").expect("built-in light theme")
        };
        SemanticStyles::with_brand_accent(base, geom::PPTX_BRAND)
    }

    fn preedit(&self) -> Option<String> {
        if !self.editor.composing() {
            return None;
        }
        // The editor keeps the composing syllable immediately before the byte caret.
        let text = match (&self.ui.edit_mode, &self.right_drawer) {
            (EditMode::Normal, Some(drawer)) => &drawer.query,
            _ => &self.draft,
        };
        let prefix = text.get(..self.editor.caret)?;
        Some(prefix.chars().next_back()?.to_string())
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
            self.manip = DirectManipState::default();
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
        frame_view!(self)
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
        self.manip = DirectManipState::default();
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
        // Navigation already updates the selection. Merely previewing from
        // the start should leave the editor's slide and shape intact.
        self.ui.slideshow = None;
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
            Save | SaveAs if self.read_only => anyhow::bail!("writes disabled by --read-only"),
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
            ToggleNotes => self.begin_inline(current()?.slide_id, EditNotes)?,
            ToggleNotesPane => self.ui.notes_open = !self.ui.notes_open,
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
            FontFamily | FontSize | FontSizeUp | FontSizeDown | ToggleBold | ToggleItalic
            | ToggleUnderline | TextColor | ToggleBullets | CycleAlign | ShapeFill
            | ShapeOutline | ToggleFormatDrawer | LayoutGallery | ThemeGallery | ShapeGallery
            | ArrangeMenu | InsertArrow | InsertPicture | InsertChart | InsertConnector
            | InsertHyperlink => {}
            ToggleFilesDrawer => self.toggle_drawer(DrawerKind::Files),
            ToggleReviewDrawer => self.toggle_drawer(DrawerKind::Review),
            ToggleAuditDrawer => self.toggle_drawer(DrawerKind::Audit),
            ExportPdf | ExportPng | ExportMarkdown | PrintDeck => {
                anyhow::ensure!(!self.read_only, "writes disabled by --read-only");
                export_dialog::open(self, action);
            }
            Copy | Cut | Paste | GroupShapes | UngroupShapes | BringForward | SendBackward
            | BringToFront | SendToBack | AlignLeft | AlignCenter | AlignRight | AlignTop
            | AlignMiddle | AlignBottom | DistributeH | DistributeV => {
                canvas_edit::perform_action(self, action)?
            }
        }
        Ok(())
    }

    fn toggle_drawer(&mut self, kind: DrawerKind) {
        let previous = self.right_drawer.take();
        if previous.as_ref().is_none_or(|d| d.kind != kind) {
            self.right_drawer = Some(RightDrawerState {
                kind,
                width: previous.and_then(|d| d.width),
                ..Default::default()
            });
        }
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
            (None, notes)
        } else {
            let shapes = deck.shapes(slide_id)?;
            let shape = if action == InsertTextBox {
                selected_shape(
                    shapes,
                    self.ui.selected_shape_id.context("No shape selected")?,
                )
            } else {
                shapes.into_iter().find(|s| {
                    matches!(s.kind, ShapeKind::Shape { .. })
                        && s.placeholder.as_ref().is_some_and(|p| match action {
                            EditTitle => matches!(p.kind.as_str(), "title" | "ctrTitle"),
                            _ => matches!(p.kind.as_str(), "body" | "obj" | "subTitle"),
                        })
                })
            };
            match shape {
                Some(ShapeNode {
                    id,
                    kind: ShapeKind::Shape { text, .. },
                    ..
                }) => (Some(id), *text.unwrap_or_default()),
                _ if action == InsertTextBox => anyhow::bail!("Select a shape that supports text"),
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
        self.commit_active_edit();
    }

    pub(super) fn commit_active_edit(&mut self) -> bool {
        self.editor.flush();
        let result = if self.manip.text_draft.is_some() {
            canvas_edit::finish_text(self, true)
        } else {
            self.submit_input().map(|()| self.cancel_inline_edit())
        };
        if let Err(err) = result {
            self.toasts.error(err.to_string());
            return false;
        }
        true
    }

    fn submit_input(&mut self) -> Result<()> {
        match self.ui.edit_mode {
            EditMode::OpenPath | EditMode::SaveAs => {
                let path = self.scope.resolve(&self.draft)?;
                if matches!(self.ui.edit_mode, EditMode::OpenPath) {
                    self.replace_session(DeckSession::open(path)?);
                } else {
                    anyhow::ensure!(!self.read_only, "writes disabled by --read-only");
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
        self.clear_inline_state();
        self.editor = Editor::new(self.ui.ko);
        self.draft.clear();
        self.inline_target = None;
        self.pending_confirm = None;
        self.ui.edit_mode = EditMode::Normal;
    }

    pub(super) fn clear_inline_state(&mut self) {
        self.manip.text_draft = None;
        self.scene = None;
    }
}

impl StudioApp {
    fn prepare_layout(&mut self, area: Rect, cell: (u16, u16)) {
        self.ui.last_cell_px = cell;
        self.layout = StudioLayout::with_drawer(area, &self.ui, self.right_drawer.as_ref());
        let size = &self.session.deck().summary().slide_size;
        let (w, h) = (size.cx_emu as f32 / 12700., size.cy_emu as f32 / 12700.);
        self.viewport = if self.ui.slideshow.is_some() {
            SlideViewport::fullscreen(area, cell, w, h)
        } else {
            SlideViewport::compute(
                self.layout.canvas,
                cell,
                w,
                h,
                self.ui.zoom,
                self.ui.zoom_fit,
            )
        };
        self.editor
            .set_width(self.layout.notes.width.saturating_sub(2));
    }

    pub fn paint_pixel_regions(
        &mut self,
        compositor: &mut StudioCompositor,
        proto: TerminalImageProtocol,
        cell: (u16, u16),
        area: Rect,
    ) -> Option<Option<(u16, u16)>> {
        self.paint(compositor, proto, cell, area, InputOutcome::Base)
    }

    fn paint(
        &mut self,
        compositor: &mut StudioCompositor,
        proto: TerminalImageProtocol,
        cell: (u16, u16),
        area: Rect,
        damage: InputOutcome,
    ) -> Option<Option<(u16, u16)>> {
        if area.is_empty() || cell.0 == 0 || cell.1 == 0 {
            return None;
        }
        self.protocol = proto;
        self.prepare_layout(area, cell);
        let layout = self.layout;
        let show = self.ui.slideshow.is_some();
        let full = damage == InputOutcome::Base;
        if full {
            self.hits.clear();
            let p = self.palette();
            let rects = [
                layout.top,
                layout.left,
                layout.canvas,
                layout.notes,
                layout.status,
                layout.right_drawer,
            ];
            let specs = std::array::from_fn(|i| RegionSpec {
                rect: rects[i],
                background: if show && i == SLOT_CANVAS {
                    [0, 0, 0, 255]
                } else {
                    p.chrome_bg
                },
                kitty_base: SLOT_KITTY_BASES[i],
            });
            if !compositor.layout(specs, cell) {
                return None;
            }
            if let Some(id) = self.current_slide_id() {
                if let Err(e) = self.ensure_scene(id) {
                    self.toasts.error(e.to_string());
                    return None;
                }
            }
        }
        let view = frame_view!(self);
        let StudioFonts { fonts, swash } = &mut self.fonts;
        compositor.reset_overlays();
        if show {
            let canvas = compositor.region_mut(SLOT_CANVAS);
            if full {
                let scene = view.scene?;
                slideshow::paint_slideshow_base(
                    &view,
                    scene,
                    &mut self.media,
                    fonts,
                    swash,
                    &mut canvas.surface(),
                );
            }
            slideshow::paint_slideshow_overlay(&view, fonts, swash, &mut canvas.overlay_rgba()?);
            self.ui.slideshow.as_mut()?.overlay_dirty = false;
            return Some(None);
        }

        let mut cursor = None;
        // A draft does not change hit geometry. Keep the live map, including
        // the z-order of a compact filmstrip over the notes pane.
        let mut scratch = HitMap::new();
        let hits = if full { &mut self.hits } else { &mut scratch };
        for slot in 0..SLOT_KITTY_BASES.len() {
            let region = compositor.region_mut(slot);
            if region.rect.is_empty() || (!full && slot != SLOT_NOTES) {
                continue;
            }
            let safe_height = region.safe_height(proto);
            let mut surf = region.surface();
            if safe_height < surf.height() {
                surf.set_tail_bands(vec![(
                    0,
                    surf.width() as i32,
                    safe_height as i32,
                    surf.height() as i32,
                )]);
            }
            match slot {
                SLOT_LEFT => filmstrip::paint_left(
                    &view,
                    &mut self.thumbs,
                    &mut self.media,
                    fonts,
                    swash,
                    &mut surf,
                    hits,
                ),
                SLOT_CANVAS => {
                    if let Some(scene) = view.scene {
                        cursor = canvas_edit::paint_canvas_stage(
                            &view,
                            scene,
                            &mut self.media,
                            fonts,
                            swash,
                            &mut surf,
                            hits,
                        );
                    } else {
                        surf.clear(view.palette.desk_bg);
                    }
                }
                _ => {
                    let mut ctx = DrawCtx {
                        surf: &mut surf,
                        palette: &view.palette,
                        fonts,
                        swash,
                    };
                    match slot {
                        SLOT_RIGHT_DRAWER => {
                            paint_drawer(&view, &mut ctx, hits, layout.right_drawer)
                        }
                        SLOT_TOP => chrome::paint_top(&view, &mut ctx, hits),
                        SLOT_NOTES => {
                            cursor = notes_pane::paint_notes(&view, &mut ctx, hits).or(cursor)
                        }
                        SLOT_STATUS => chrome::paint_status(&view, &mut ctx, hits),
                        _ => unreachable!(),
                    }
                }
            }
        }
        if let Some(strip) = layout.filmstrip_overlay {
            compositor
                .composite_overlay(strip, |mut surf| {
                    filmstrip::paint_filmstrip_overlay(
                        &view,
                        &mut self.thumbs,
                        &mut self.media,
                        fonts,
                        swash,
                        &mut surf,
                        hits,
                    );
                })
                .then_some(())?;
        }
        if let Some(rect) = layout.right_drawer_overlay {
            compositor
                .composite_overlay(rect, |mut surf| {
                    let mut slot = chrome::Slot {
                        area: rect,
                        surf: &mut surf,
                        fonts,
                        swash,
                        hits,
                    };
                    slot.tile(&view, rect, |bar| {
                        paint_drawer(&view, bar.ctx, bar.hits, rect)
                    });
                })
                .then_some(())?;
        }
        if !matches!(
            self.ui.edit_mode,
            EditMode::Normal | EditMode::InlineText { .. }
        ) {
            compositor
                .composite_overlay(area, |mut surf| {
                    let mut slot = chrome::Slot {
                        area,
                        surf: &mut surf,
                        fonts,
                        swash,
                        hits,
                    };
                    slot.tile(&view, area, |bar| {
                        cursor = if let EditMode::Export(state) = &view.ui.edit_mode {
                            export_dialog::paint(&view, state, bar.ctx, bar.hits)
                        } else {
                            chrome::paint_modal_overlay(&view, bar.ctx, bar.hits)
                        };
                    });
                })
                .then_some(())?;
        }
        Some(cursor)
    }

    /// Capture the exact presented pixels, including region-spanning overlays.
    pub fn render_pixel_rgba(
        &mut self,
        area: Rect,
        cell: (u16, u16),
    ) -> Option<(u32, u32, Vec<u8>)> {
        let mut compositor = PixelCompositor::default();
        self.paint_pixel_regions(&mut compositor, TerminalImageProtocol::Kitty, cell, area)?;
        let width = u32::from(area.width) * u32::from(cell.0);
        let height = u32::from(area.height) * u32::from(cell.1);
        let stride = width as usize * 4;
        let mut out = vec![0; stride.checked_mul(height as usize)?];
        for slot in 0..SLOT_KITTY_BASES.len() {
            let region = compositor.region(slot);
            let rect = region.rect;
            if rect.is_empty() {
                continue;
            }
            let x = usize::from(rect.x - area.x) * usize::from(cell.0) * 4;
            let y = usize::from(rect.y - area.y) * usize::from(cell.1);
            let bytes = usize::from(rect.width) * usize::from(cell.0) * 4;
            for (i, row) in region.present_rgba().chunks_exact(bytes).enumerate() {
                let start = (i + y) * stride + x;
                out[start..start + bytes].copy_from_slice(row);
            }
        }
        Some((width, height, out))
    }

    fn draw_text(&mut self, frame: &mut ratatui::Frame<'_>) -> Result<()> {
        self.hits.clear();
        let show = self.ui.slideshow.is_some();
        self.prepare_layout(frame.area(), (1, 2));
        if let Some(id) = self.current_slide_id() {
            self.ensure_scene(id)?;
        }
        let view = frame_view!(self);
        if show {
            slideshow::render_slideshow_halfblock(
                frame,
                &view,
                view.scene.context("No slide selected")?,
                &mut self.media,
                &mut self.fonts.fonts,
                &mut self.fonts.swash,
            );
        } else {
            text_ui::draw_text_ui(frame, &view, &mut self.hits);
        }
        Ok(())
    }
}

fn paint_drawer(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
    area: Rect,
) {
    if view
        .right_drawer
        .is_some_and(|d| d.kind == DrawerKind::Format)
    {
        format_drawer::paint_pixel(view, ctx, hits);
    } else {
        review_drawer::paint(view, ctx, hits, area);
    }
}

#[derive(Default)]
struct Display {
    compositor: StudioCompositor,
    tracker: PixelLayerTracker,
    caps: bitefoundry_media::TerminalGraphicsCaps,
    text: Option<Terminal<CrosstermBackend<io::Stdout>>>,
}

impl Display {
    fn probe(&mut self, app: &mut StudioApp, protocol: ProtocolArg) {
        let (caps, passthrough) =
            probe_terminal_graphics_caps_with_passthrough(protocol.to_preference());
        self.caps = caps;
        self.compositor.set_tmux_passthrough(passthrough);
        app.protocol = caps.protocol;
        app.text_ui = caps.protocol == TerminalImageProtocol::Halfblock;
        if app.text_ui && protocol != ProtocolArg::Halfblock {
            app.toasts.warn("No graphics reply. Using text view.");
        }
    }

    fn clear(&mut self, out: &mut impl Write) -> io::Result<()> {
        self.text = None;
        self.compositor.delete_all_kitty(out)?;
        self.tracker.reset();
        out.write_all(b"\x1b[2J\x1b[H")?;
        out.flush()
    }

    fn draw(
        &mut self,
        app: &mut StudioApp,
        area: Rect,
        damage: InputOutcome,
        out: &mut impl Write,
    ) -> Result<()> {
        if area.is_empty() {
            return Ok(());
        }
        let proto = self.caps.protocol;
        if !app.text_ui && proto != TerminalImageProtocol::Halfblock {
            if let Some(cursor) =
                app.paint(&mut self.compositor, proto, self.caps.cell_px, area, damage)
            {
                self.compositor.emit(out, proto, &mut self.tracker, &[])?;
                if let Some((x, y)) = cursor {
                    write!(out, "\x1b[{};{}H\x1b[?25h", y + 1, x + 1)?;
                } else {
                    out.write_all(b"\x1b[?25l")?;
                }
                return Ok(());
            }
            self.clear(out)?;
            app.toasts
                .warn("Graphics unavailable at this size. Using text view.");
            app.text_ui = true;
        }
        let area = Rect {
            height: area.height.min(u16::MAX / area.width),
            ..area
        };
        if is_safe_terminal_area(area) {
            if self.text.is_none() {
                self.text = Some(Terminal::with_options(
                    CrosstermBackend::new(io::stdout()),
                    ratatui::TerminalOptions {
                        viewport: Viewport::Fixed(area),
                    },
                )?);
            }
            self.text
                .as_mut()
                .unwrap()
                .try_draw(|frame| app.draw_text(frame).map_err(io::Error::other))?;
        }
        Ok(())
    }
}

pub fn run_studio(
    path: Option<&Path>,
    protocol: ProtocolArg,
    text_ui: bool,
    ko: bool,
) -> Result<()> {
    run_scoped(
        path,
        UiFlags {
            protocol,
            text_ui,
            ko,
        },
        PathScope::default(),
        false,
    )
}

pub(crate) fn run_scoped(
    path: Option<&Path>,
    flags: UiFlags,
    scope: PathScope,
    read_only: bool,
) -> Result<()> {
    let session = match path {
        Some(path) => DeckSession::open(path)?,
        None => DeckSession::blank()?,
    };
    let mut app = StudioApp::new(session, flags.ko, flags.text_ui);
    app.scope = scope;
    app.read_only = read_only;
    let mut guard = TerminalGuard::enter_with_options(TerminalOptions {
        mouse: false,
        focus_change: true,
        keyboard_enhancement: true,
        ..Default::default()
    })?;
    let mut display = Display::default();
    if !app.text_ui {
        display.probe(&mut app, flags.protocol);
    }
    guard.set_mouse_capture(true)?;
    let (events, reader) = EventReader::spawn_channel()?;
    let mut out = io::BufWriter::new(io::stdout());
    let result = (|| -> Result<()> {
        let (w, h) = terminal::size()?;
        let mut area = Rect::new(0, 0, w, h);
        let mut pacer = FramePacer::default();
        let mut damage = InputOutcome::Base;
        let mut hud_due = None;
        while !app.quit {
            let now = Instant::now();
            if app.toasts.tick(now) && app.ui.slideshow.is_none() {
                damage = InputOutcome::Base;
            }
            if hud_due.is_some_and(|due| now >= due) {
                damage = damage.max(InputOutcome::Overlay);
                hud_due = None;
            }
            let frame = if damage != InputOutcome::Ignored {
                pacer.next_render_deadline(now)
            } else {
                None
            };
            if damage != InputOutcome::Ignored && frame.is_none() {
                let sync = SyncGuard::begin()?;
                display.draw(&mut app, area, damage, &mut out)?;
                out.flush()?;
                sync.finish()?;
                pacer.mark_rendered(now);
                damage = InputOutcome::Ignored;
                hud_due = app
                    .ui
                    .slideshow
                    .as_ref()
                    .filter(|s| s.presenter_hud)
                    .map(|s| {
                        s.started_at + Duration::from_secs(s.started_at.elapsed().as_secs() + 1)
                    });
            }
            let deadline = [frame, hud_due, app.toasts.next_expiry()]
                .into_iter()
                .flatten()
                .min();
            let ev = match deadline {
                None => reader.recv()?,
                Some(at) => match reader.recv_timeout(at.saturating_duration_since(Instant::now()))
                {
                    Ok(ev) => ev,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(e) => return Err(e.into()),
                },
            };
            let was_text = app.text_ui;
            if let Event::Resize(w, h) = ev {
                area = Rect::new(0, 0, w, h);
                display.clear(&mut out)?;
                if !was_text {
                    refresh_cell_px_paused(Some(&events), &guard, || {
                        refresh_cell_pixel_size_with_passthrough(
                            &mut display.caps,
                            display.compositor.tmux_passthrough(),
                        )
                    });
                }
            }
            damage = damage.max(input::handle_event(&mut app, ev, area));
            if was_text != app.text_ui {
                display.clear(&mut out)?;
                if !app.text_ui {
                    refresh_cell_px_paused(Some(&events), &guard, || {
                        display.probe(&mut app, flags.protocol)
                    });
                }
            }
        }
        Ok(())
    })();
    let cleanup = display.clear(&mut out);
    drop(events);
    guard.restore()?;
    cleanup?;
    result
}

fn selected_shape(shapes: Vec<ShapeNode>, id: u32) -> Option<ShapeNode> {
    shapes.into_iter().find_map(|s| {
        if s.id == id {
            Some(s)
        } else if let ShapeKind::Group { children, .. } = s.kind {
            selected_shape(children, id)
        } else {
            None
        }
    })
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
    fn drawer_and_export_actions_survive_resize_and_slideshow() -> Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        let wide = Rect::new(0, 0, 160, 40);
        let narrow = Rect::new(0, 0, 80, 24);
        let cell = (6, 12);
        app.perform_action(ToggleFilesDrawer);
        app.right_drawer.as_mut().unwrap().width = Some(32);
        app.render_pixel_rgba(wide, cell).unwrap();
        assert_eq!(app.layout.right_drawer.width, 32);
        app.perform_action(ToggleReviewDrawer);
        app.render_pixel_rgba(narrow, cell).unwrap();
        let overlay = app.layout.right_drawer_overlay.unwrap();
        assert_eq!(overlay.width, 32);
        assert_eq!(
            app.hits.hit(overlay.x, overlay.y),
            Some(StudioHit::Action(ToggleReviewDrawer))
        );
        app.perform_action(ToggleAuditDrawer);
        app.start_slideshow(false);
        app.render_pixel_rgba(wide, cell).unwrap();
        assert_eq!(app.layout.right_drawer, Rect::ZERO);
        assert!(app.layout.right_drawer_overlay.is_none());
        app.exit_slideshow();
        app.render_pixel_rgba(wide, cell).unwrap();
        assert_eq!(app.layout.right_drawer.width, 32);
        app.perform_action(ToggleAuditDrawer);
        assert!(app.right_drawer.is_none());

        for (index, action) in [ExportPdf, ExportPng, ExportMarkdown, PrintDeck]
            .into_iter()
            .enumerate()
        {
            app.perform_action(action);
            let EditMode::Export(state) = &app.ui.edit_mode else {
                panic!("missing export dialog")
            };
            assert_eq!((state.format_idx, state.dpi), (index, 150));
            app.render_pixel_rgba(narrow, cell).unwrap();
            app.cancel_inline_edit();
        }
        assert!(matches!(app.ui.edit_mode, EditMode::Normal));
        Ok(())
    }

    #[test]
    fn sixel_status_text_uses_only_complete_bands() -> Result<()> {
        use TerminalImageProtocol::{Kitty, Sixel};
        let mut app = StudioApp::blank(false, false)?;
        let mut compositor = StudioCompositor::default();
        let area = Rect::new(0, 0, 100, 24);
        let mut status = |protocol, height| {
            app.paint_pixel_regions(&mut compositor, protocol, (8, height), area)
                .unwrap();
            assert_eq!(app.frame_view().protocol, protocol);
            compositor.region(SLOT_STATUS).base_rgba.clone()
        };
        assert!(status(Sixel, 18) == status(Kitty, 18));
        assert!(status(Sixel, 17) != status(Kitty, 17));
        Ok(())
    }

    #[test]
    fn tmux_kitty_damage_and_cleanup() -> Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        let mut display = Display::default();
        display.caps.protocol = TerminalImageProtocol::Kitty;
        display.caps.cell_px = (7, 14);
        display.compositor.set_tmux_passthrough(true);
        let area = Rect::new(0, 0, 110, 32);
        let mut out = Vec::new();
        app.perform_action(EditNotes);
        display.draw(&mut app, area, InputOutcome::Base, &mut out)?;
        assert!(std::str::from_utf8(&out)?.contains("tmux;"));
        let canvas = &mut display.compositor.region_mut(SLOT_CANVAS).base_rgba;
        // A fresh base paint would overwrite this sentinel.
        canvas[..4].copy_from_slice(&[1, 2, 3, 255]);
        let notes = display.compositor.region(SLOT_NOTES).base_rgba.clone();
        let damage = input::handle_event(&mut app, Event::Paste("발표".into()), area);
        display.draw(&mut app, area, damage, &mut out)?;
        assert_eq!(
            &display.compositor.region(SLOT_CANVAS).base_rgba[..4],
            &[1, 2, 3, 255]
        );
        assert!(notes != display.compositor.region(SLOT_NOTES).base_rgba);
        app.cancel_inline_edit();
        app.start_slideshow(false);
        display.draw(&mut app, area, InputOutcome::Base, &mut out)?;
        for slot in [
            SLOT_TOP,
            SLOT_LEFT,
            SLOT_NOTES,
            SLOT_STATUS,
            SLOT_RIGHT_DRAWER,
        ] {
            assert_eq!(display.compositor.region(slot).rect, Rect::ZERO);
            assert_eq!(display.compositor.placed_bands(slot), 0);
        }
        let canvas = &mut display.compositor.region_mut(SLOT_CANVAS).base_rgba;
        canvas[..4].copy_from_slice(&[1, 2, 3, 255]);
        app.perform_action(TogglePresenterHud);
        display.draw(&mut app, area, InputOutcome::Overlay, &mut out)?;
        let canvas = display.compositor.region(SLOT_CANVAS);
        assert_eq!(&canvas.base_rgba[..4], &[1, 2, 3, 255]);
        assert!(canvas.present_rgba() != canvas.base_rgba);
        out.clear();
        display.clear(&mut out)?;
        assert!(std::str::from_utf8(&out)?.contains("d=I,i="));
        assert_eq!(display.compositor.placed_bands(SLOT_CANVAS), 0);
        Ok(())
    }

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
        assert!(!app.commit_active_edit());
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
    fn frame_tracks_composition_history_toast_and_slide() -> Result<()> {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut app = StudioApp::blank(true, true)?;
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24))?;
        terminal.draw(|frame| app.draw_text(frame).unwrap())?;
        let view = app.frame_view();
        assert_eq!(view.scene.unwrap().slide_id, app.ui.selected_slide_id);
        assert!(!view.can_undo && !view.can_redo);
        assert_eq!(view.styles.brand_accent(), Some(&geom::PPTX_BRAND));
        let layout = view.active_layout_name;
        app.toasts.error("Failed");
        app.perform_action(EditNotes);
        app.draft = "Z".into();
        for ch in "gks".chars() {
            app.editor.edit(
                &mut app.draft,
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                true,
            );
        }
        let view = app.frame_view();
        assert_eq!(view.preedit.as_deref(), Some("한"));
        assert_eq!(view.active_layout_name, layout);
        assert_eq!(
            view.toast,
            Some(("Failed".into(), bitefoundry_tui_chrome::ToastLevel::Error))
        );
        assert!(app.commit_active_edit());
        assert_eq!(app.active_notes_text(), "한Z");
        let view = app.frame_view();
        assert!(view.preedit.is_none() && view.can_undo && !view.can_redo);
        app.perform_action(Undo);
        assert!(!app.frame_view().can_undo && app.frame_view().can_redo);
        Ok(())
    }

    #[test]
    fn canvas_commit_and_cancel_clear_live_scene() -> Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        app.perform_action(InsertTextBox);
        let id = app.ui.selected_shape_id.unwrap();
        app.cancel_inline_edit();
        canvas_edit::begin_text(&mut app, id, None)?;
        app.editor.paste(&mut app.draft, " edited", true);
        let expected = app.draft.clone();
        assert!(app.commit_active_edit());
        assert!(app.manip.text_draft.is_none() && app.scene.is_none());
        canvas_edit::begin_text(&mut app, id, None)?;
        assert_eq!(app.draft, expected);
        app.ensure_scene(app.ui.selected_slide_id)?;
        app.cancel_inline_edit();
        assert!(app.manip.text_draft.is_none() && app.scene.is_none());
        Ok(())
    }

    #[test]
    fn format_drawer_is_not_a_review_target() -> Result<()> {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut app = StudioApp::blank(false, false)?;
        app.toggle_drawer(DrawerKind::Format);
        for ev in [
            Event::Paste("test".into()),
            Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)),
        ] {
            assert_eq!(review_drawer::handle_event(&mut app, &ev), None);
        }
        let drawer = app.right_drawer.unwrap();
        assert_eq!(drawer.kind, DrawerKind::Format);
        assert!(drawer.query.is_empty());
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
        assert_eq!(palette.entries.len(), 86);
        assert_eq!(palette.entries.len(), actions::ACTIONS.len());
        for (index, a) in actions::ACTIONS.iter().enumerate() {
            assert_eq!(a.id as usize, index);
            assert_eq!(actions::meta(a.id), a);
            assert_eq!(palette.entries[index].label, a.label(true));
        }
        app.perform_action(ToggleFilmstrip);
        assert!(!app.ui.filmstrip_open && matches!(app.ui.edit_mode, EditMode::Normal));
        app.perform_action(ToggleNotesPane);
        assert!(!app.ui.notes_open);
        app.perform_action(ToggleNotes);
        assert!(
            app.ui.notes_open
                && matches!(
                    app.ui.edit_mode,
                    EditMode::InlineText { is_notes: true, .. }
                )
        );
        app.cancel_inline_edit();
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
