//! Shared state for the pixel and text presentation workspaces.
pub mod chrome;
pub mod clipboard;
pub mod filmstrip;
pub mod notes_pane;

pub mod actions;
pub mod audit_drawer;
pub mod canvas_edit;
pub mod dialogs;
pub mod export_dialog;
pub mod format_drawer;
pub mod geom;
pub mod icons;
pub mod input;
pub mod layout;
pub mod live;
pub mod popovers;
pub mod review_drawer;
pub mod selection_pane;
pub mod slideshow;
pub mod text_ui;
pub mod theme_prefs;

pub use actions::{ActionId, FocusContext, RibbonTabId};
pub use geom::{
    ColorTarget, DirectManipState, DragKind, DrawerKind, EditMode, ExportDialogState, FindMatch,
    FindReplaceState, FormatPainterMode, InPlaceTextDraft, RecentFiles, ResizeHandle,
    RibbonPopover, RightDrawerState, SlideViewport, SlideshowState, SnapGuide, StudioFrameView,
    StudioHit, StudioUiState, TriState, ViewMode,
};
pub use layout::StudioLayout;

use crate::{
    audit::{plain, SlideAudit},
    cli::{ProtocolArg, UiFlags},
    ops::{OpsError, PathScope},
    render::{
        fonts::NO_FONTS, load_embedded_fonts, EmbeddedFontStatus, MediaCache, PlaceholderGuide,
        SlideScene,
    },
    session::{DeckSession, SaveOptions},
};
use anyhow::{Context, Result};
use bitefoundry_media::{
    detect_graphics_caps_auto, probe_terminal_graphics_caps_with_passthrough,
    refresh_cell_pixel_size_with_passthrough, PixelLayerTracker, TerminalImageProtocol,
};
use bitefoundry_pixel_ui::{DrawCtx, PixelCompositor, RegionSpec, StudioPalette};
use bitefoundry_pptx::{
    builtin_themes, xml_util, AnimationNode, BulletSpec, ColorSpec, CommentEntry, CoreProperties,
    EditOptions, EditReplay, FillSpec, GraphicFrameKind, HeaderFooterSpec, HyperlinkAction,
    LayoutInfo, LineSpec, PackagePatch, PlaceholderRef, PptxEdit, PptxError, ShapeGeom, ShapeKind,
    ShapeNode, SlideSize, TableCell, TableData, TableRow, TextAlign, TextBody, TextParagraph,
    TextRun, TextStyle, Transform2D, WorkingParts,
};
use bitefoundry_runtime::sanitize_terminal_inline;
use bitefoundry_theme::{builtin_theme, editorial_dark, SemanticStyles, ThemePickerState};
use bitefoundry_tui_chrome::{
    event_invalidates_hitmap, is_safe_terminal_area, refresh_cell_px_paused, ConfirmSpec, Editor,
    EventReader, FramePacer, PaletteState, SyncGuard, TermEventBacklog, TerminalGuard,
    TerminalOptions, ToastLevel, ToastQueue, BATCH_EVENT_CAP, BATCH_TIME_CAP,
};
use bitefoundry_tui_mouse::{ClickTracker, HitMap};
use dialogs::{DialogField, DialogKind, DialogOutcome, DialogState};
use geom::{CanvasRasterCache, DirtySlots, PaintKey};
use input::InputOutcome;
use live::StudioEvent;
use ratatui::{
    backend::CrosstermBackend,
    crossterm::{
        event::{Event, MouseEventKind},
        terminal,
    },
    layout::Rect,
    Terminal, Viewport,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, RecvError, RecvTimeoutError},
        Arc,
    },
    time::{Duration, Instant},
};
use unicode_width::UnicodeWidthStr;

pub const SLOT_TOP: usize = 0;
pub const SLOT_LEFT: usize = 1;
pub const SLOT_CANVAS: usize = 2;
pub const SLOT_NOTES: usize = 3;
pub const SLOT_STATUS: usize = 4;
pub const SLOT_RIGHT_DRAWER: usize = 5;
pub const SLOT_FIND: usize = 6;
pub const SLOT_KITTY_BASES: [u32; 7] = [15000, 15200, 4300, 15400, 15600, 15800, 16000];
pub type StudioCompositor = PixelCompositor<{ SLOT_KITTY_BASES.len() }>;

pub struct StudioFonts {
    pub fonts: cosmic_text::FontSystem,
    pub swash: cosmic_text::SwashCache,
    /// False until the OS fonts are scanned, which the first shaped text needs.
    pub(crate) system_loaded: bool,
    /// Changes whenever the font set changes, so font-dependent caches can key on it.
    pub(crate) font_gen: u64,
    pub(crate) shared_db: Option<Arc<cosmic_text::fontdb::Database>>,
    pub(crate) embedded_loaded: bool,
    pub(crate) embedded_for: Option<(u64, u64)>,
}

fn empty_font_system() -> cosmic_text::FontSystem {
    cosmic_text::FontSystem::new_with_locale_and_db(
        "en-US".into(),
        cosmic_text::fontdb::Database::new(),
    )
}

/// Whether `fonts` has a face that shapes Hangul.
fn shapes_hangul(fonts: &mut cosmic_text::FontSystem) -> bool {
    let mut buf = cosmic_text::Buffer::new(fonts, cosmic_text::Metrics::new(16.0, 20.0));
    buf.set_text(
        "가",
        &cosmic_text::Attrs::new(),
        cosmic_text::Shaping::Advanced,
        None,
    );
    buf.shape_until_scroll(fonts, false);
    let found = buf
        .layout_runs()
        .any(|r| r.glyphs.iter().any(|g| g.glyph_id != 0));
    found
}

/// What the status bar says while text on the canvas shows as empty boxes.
fn missing_glyphs_banner(scene: &SlideScene, ko: bool) -> Option<(String, ToastLevel)> {
    let warnings = scene.missing_glyphs.warnings();
    let w = warnings.first()?;
    let (count, chars) = (w.count, sanitize_terminal_inline(&w.sample_chars));
    let message = if ko {
        format!("글꼴에 없는 글자 {count}개 ({chars}) — 글꼴을 설치하거나 --font-dir를 지정하세요")
    } else {
        format!("{count} characters have no font ({chars}) — install one or use --font-dir")
    };
    Some((message, ToastLevel::Warning))
}

/// What the status bar says while the file on disk holds an external version.
fn external_change_banner(ko: bool) -> (String, ToastLevel) {
    let message = if ko {
        "디스크의 파일이 변경되었습니다 — [R] 다시 불러오기 · [K] 내 편집 유지"
    } else {
        "The file changed on disk — [R] Reload · [K] Keep my edits"
    };
    (message.into(), ToastLevel::Warning)
}

impl StudioFonts {
    fn with_fonts(fonts: cosmic_text::FontSystem, system_loaded: bool) -> Self {
        Self {
            fonts,
            swash: cosmic_text::SwashCache::new(),
            system_loaded,
            font_gen: u64::from(system_loaded),
            shared_db: None,
            embedded_loaded: false,
            embedded_for: None,
        }
    }

    /// No faces at all: nothing scans the OS fonts until [`Self::ensure_system_loaded`].
    pub(crate) fn empty() -> Self {
        Self::with_fonts(empty_font_system(), false)
    }

    pub(crate) fn is_system_loaded(&self) -> bool {
        self.system_loaded
    }

    pub(crate) fn font_gen(&self) -> u64 {
        self.font_gen
    }

    /// Scan the OS fonts once. True when this call loaded them.
    pub(crate) fn ensure_system_loaded(&mut self) -> bool {
        if self.system_loaded {
            return false;
        }
        self.fonts = crate::render::fonts::font_system();
        self.system_loaded = true;
        self.embedded_loaded = false;
        self.embedded_for = None;
        self.bump_font_gen();
        true
    }

    pub(crate) fn bump_font_gen(&mut self) {
        self.font_gen = self.font_gen.wrapping_add(1);
        self.shared_db = None;
        self.swash = cosmic_text::SwashCache::new();
    }

    /// Drop a previous deck's embedded fonts. Costs nothing when none were added.
    pub(crate) fn reset_embedded_if_loaded(&mut self) -> bool {
        self.embedded_for = None;
        if !self.embedded_loaded {
            return false;
        }
        self.fonts = if self.system_loaded {
            crate::render::fonts::font_system()
        } else {
            empty_font_system()
        };
        self.embedded_loaded = false;
        self.bump_font_gen();
        true
    }

    pub(crate) fn shared_db(&mut self) -> Arc<cosmic_text::fontdb::Database> {
        let fonts = &self.fonts;
        Arc::clone(
            self.shared_db
                .get_or_insert_with(|| Arc::new(fonts.db().clone())),
        )
    }

    pub(crate) fn trim_swash(&mut self) {
        self.swash = cosmic_text::SwashCache::new();
    }
}

struct InlineTarget {
    slide_id: u32,
    action: ActionId,
    original: TextBody,
}

impl Default for StudioFonts {
    fn default() -> Self {
        Self::with_fonts(crate::render::fonts::font_system(), true)
    }
}

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

fn next_session_id() -> u64 {
    NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed)
}

/// The active slide's parsed parts for one package revision.
struct ActiveSlideCache {
    /// (session_id, deck_epoch, package revision, slide_id)
    key: (u64, u64, u64, u32),
    shapes: Vec<ShapeNode>,
    notes: String,
    comments: Vec<CommentEntry>,
    /// The selection `text_states` was computed for.
    sel_key: Vec<u32>,
    text_states: [TriState; 3],
    animations: Vec<AnimationNode>,
    hidden_shapes: BTreeSet<u32>,
}

static NO_IDS: BTreeSet<u32> = BTreeSet::new();

/// Searchable text of the whole deck for one package revision.
struct FindCorpus {
    /// (session_id, deck_epoch, package revision)
    key: (u64, u64, u64),
    entries: Vec<FindEntry>,
}

/// (slide_id, slide index, shape id, source kind, text, ASCII-lowercased text)
type FindEntry = (u32, usize, Option<u32>, &'static str, String, String);

pub struct StudioApp {
    pub session: DeckSession,
    pub deck_epoch: u64,
    pub dirty: bool,
    pub ui: StudioUiState,
    pub right_drawer: Option<RightDrawerState>,
    pub manip: DirectManipState,
    pub text_ui: bool,
    no_color: bool,
    pub quit: bool,
    pub toasts: ToastQueue,
    pub hits: HitMap<StudioHit>,
    pub editor: Editor,
    pub draft: String,
    pub fonts: StudioFonts,
    pub media: MediaCache,
    pub thumbs: filmstrip::ThumbnailCache,
    clicks: ClickTracker,
    /// The status bar zoom slider follows the pointer until release.
    zoom_drag: bool,
    drawer_focus: bool,
    scope: PathScope,
    pub read_only: bool,
    pub persist_prefs: bool,
    pub layout: StudioLayout,
    pub viewport: SlideViewport,
    pub protocol: TerminalImageProtocol,
    scene: Option<(u64, u32, SlideScene)>,
    // Steps from the saved revision. A new edit after undo can discard that revision.
    save_offset: Option<isize>,
    pending_confirm: Option<ActionId>,
    inline_target: Option<InlineTarget>,
    /// Badge and banner only. [`DeckSession`] alone decides whether a save may replace the file.
    pub external_changed: bool,
    live: live::Live,
    pub recent: RecentFiles,
    /// A save waiting for an overwrite, macro or signature decision.
    pending_save: Option<(Option<PathBuf>, SaveOptions)>,
    /// Edits waiting for consent to remove the deck's edit protection.
    pending_edits: Option<(Vec<PptxEdit>, Option<String>)>,
    /// New for every opened, reloaded or replaced document.
    pub(crate) session_id: u64,
    /// Bumped whenever `scene` is replaced or cleared.
    pub(crate) scene_gen: u64,
    pub(crate) media_epoch: u64,
    pub(crate) font_part_epoch: u64,
    next_slide_epoch: u64,
    /// Epoch of every slide without its own entry in `slide_epochs`.
    slide_epoch_base: u64,
    slide_epochs: BTreeMap<u32, u64>,
    dirty_slots: DirtySlots,
    /// The current event already chose its dirty slots.
    dirty_slots_recorded: bool,
    /// The next partial frame may keep the hit map.
    pub(super) preserve_hits: bool,
    batch_hits_dirty: bool,
    last_paint_key: Option<PaintKey>,
    /// Hit regions per slot and layer, merged into `hits` in z-order.
    slot_hits: [HitMap<StudioHit>; SLOT_KITTY_BASES.len()],
    divider_hits: HitMap<StudioHit>,
    compact_left_hits: HitMap<StudioHit>,
    compact_right_hits: HitMap<StudioHit>,
    overlay_hits: HitMap<StudioHit>,
    slot_cursors: [Option<(u16, u16)>; SLOT_KITTY_BASES.len()],
    overlay_cursor: Option<(u16, u16)>,
    had_overlay: bool,
    /// A painter skipped thumbnails over its budget; another frame follows.
    pub(super) pending_thumbs: bool,
    pub(super) thumb_budget: Option<usize>,
    canvas_cache: CanvasRasterCache,
    active_slide: Option<ActiveSlideCache>,
    find_corpus: Option<FindCorpus>,
    f6_locked: bool,
    ko_font_checked: bool,
    /// The status bar message last painted.
    painted_toast: Option<(String, ToastLevel)>,
    pub theme_picker: Option<ThemePickerState>,
    /// The master view's part, keyed by `master_epoch`.
    pub(super) master_scene: Option<(u64, String, SlideScene)>,
    pub(super) master_shapes_cache: Option<(u64, String, Vec<ShapeNode>)>,
    /// Bumped whenever the deck or session changes the master view's parts.
    pub(super) master_epoch: u64,
    /// Media extracted for playback.
    pub(super) temp_media_dir: Option<tempfile::TempDir>,
}

// Expand at the borrow site so the view can coexist with mutable painters,
// caches and the hit map without cloning the deck or moving the font system.
macro_rules! frame_view {
    ($app:ident) => {{
        let deck = $app.session.deck();
        let active_slide_index = $app.current_slide_index();
        let slide = deck.slides().get(active_slide_index);
        let styles = $app.styles();
        let cache = $app
            .active_slide
            .as_ref()
            .filter(|c| slide.is_some_and(|s| c.key == $app.active_slide_key(s.slide_id)));
        let ids: Vec<u32> = canvas_edit::selection(&$app).into_iter().collect();
        let [bold_state, italic_state, underline_state] = if ids.is_empty() {
            [TriState::Off; 3]
        } else {
            match cache {
                Some(c) if c.key.3 == $app.ui.selected_slide_id && c.sel_key == ids => {
                    c.text_states
                }
                Some(c) if c.key.3 == $app.ui.selected_slide_id => text_states_for(&c.shapes, &ids),
                _ => text_states_for(
                    &deck.shapes($app.ui.selected_slide_id).unwrap_or_default(),
                    &ids,
                ),
            }
        };
        let scene = $app
            .scene
            .as_ref()
            .filter(|(epoch, id, _)| {
                *epoch == $app.deck_epoch && slide.is_some_and(|s| s.slide_id == *id)
            })
            .map(|(_, _, scene)| scene);
        StudioFrameView {
            deck,
            deck_epoch: $app.deck_epoch,
            can_undo: $app.session.can_undo(),
            can_redo: $app.session.can_redo(),
            protocol: $app.protocol,
            toast: $app
                .toasts
                .current()
                .map(|t| (sanitize_terminal_inline(&t.message).into_owned(), t.level))
                .or_else(|| ($app.external_changed).then(|| external_change_banner($app.ui.ko)))
                .or_else(|| {
                    // A hovered control's tooltip shares the place. Text view draws with the
                    // terminal's fonts.
                    let (undo, redo) = ($app.session.undo_label(), $app.session.redo_label());
                    let tip = chrome::tooltip_for_hit($app.ui.hover, $app.ui.ko, undo, redo);
                    let scene = scene.filter(|_| !$app.text_ui && tip.is_none())?;
                    missing_glyphs_banner(scene, $app.ui.ko)
                }),
            preedit: $app.preedit(),
            scene,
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
            active_notes: cache.map_or_else(|| $app.active_notes_text(), |c| c.notes.clone()),
            active_slide_index,
            active_layout_name: slide
                .and_then(|s| s.layout_name.clone())
                .unwrap_or_default(),
            read_only: $app.read_only,
            external_changed: $app.external_changed,
            is_signed: $app.session.is_signed(),
            is_protected: $app.session.is_protected(),
            has_macros: $app.session.has_macros(),
            undo_label: $app.session.undo_label(),
            redo_label: $app.session.redo_label(),
            recent_files: &$app.recent.paths,
            bold_state,
            italic_state,
            underline_state,
            session_id: $app.session_id,
            scene_gen: $app.scene_gen,
            media_epoch: $app.media_epoch,
            font_gen: $app.fonts.font_gen(),
            slide_epoch_base: $app.slide_epoch_base,
            slide_epochs: &$app.slide_epochs,
            active_shapes: cache.map(|c| c.shapes.as_slice()),
            active_comments: cache.map(|c| c.comments.as_slice()),
            draw_inline_strip: true,
            f6_locked: $app.f6_locked,
            active_animations: cache.map_or(&[][..], |c| c.animations.as_slice()),
            active_hidden_shapes: cache.map_or(&NO_IDS, |c| &c.hidden_shapes),
            master_scene: $app
                .master_scene
                .as_ref()
                .filter(|(epoch, part, _)| $app.master_view_key() == Some((*epoch, part)))
                .map(|(_, _, scene)| scene),
            master_shapes: $app
                .master_shapes_cache
                .as_ref()
                .filter(|(epoch, part, _)| $app.master_view_key() == Some((*epoch, part)))
                .map(|(_, _, shapes)| shapes.as_slice()),
            theme_picker: $app.theme_picker.as_ref(),
            master_epoch: $app.master_epoch,
        }
    }};
}

impl StudioApp {
    pub fn new(session: DeckSession, ko: bool, text_ui: bool) -> Self {
        let fonts = if text_ui {
            StudioFonts::empty()
        } else {
            StudioFonts::default()
        };
        Self::new_with_fonts(session, ko, text_ui, fonts)
    }

    pub(crate) fn new_with_fonts(
        session: DeckSession,
        ko: bool,
        text_ui: bool,
        fonts: StudioFonts,
    ) -> Self {
        let selected_slide_id = session.deck().slides().first().map_or(0, |s| s.slide_id);
        let mut app = Self {
            session,
            deck_epoch: 0,
            dirty: false,
            right_drawer: None,
            manip: Default::default(),
            ui: StudioUiState {
                ko,
                ime_hangul: ko,
                selected_slide_id,
                ..Default::default()
            },
            text_ui,
            no_color: false,
            quit: false,
            toasts: ToastQueue::new(),
            hits: HitMap::new(),
            editor: Editor::new(ko),
            draft: String::new(),
            fonts,
            media: MediaCache::new(),
            thumbs: filmstrip::ThumbnailCache::new(),
            clicks: ClickTracker::new(),
            zoom_drag: false,
            drawer_focus: false,
            scope: PathScope::default(),
            read_only: false,
            persist_prefs: false,
            layout: StudioLayout::default(),
            viewport: SlideViewport::default(),
            protocol: detect_graphics_caps_auto().protocol,
            scene: None,
            save_offset: Some(0),
            pending_confirm: None,
            inline_target: None,
            external_changed: false,
            live: Default::default(),
            recent: RecentFiles::default(),
            pending_save: None,
            pending_edits: None,
            session_id: next_session_id(),
            scene_gen: 0,
            media_epoch: 0,
            font_part_epoch: 0,
            next_slide_epoch: 0,
            slide_epoch_base: 0,
            slide_epochs: BTreeMap::new(),
            dirty_slots: DirtySlots::ALL,
            dirty_slots_recorded: false,
            preserve_hits: false,
            batch_hits_dirty: false,
            last_paint_key: None,
            slot_hits: std::array::from_fn(|_| HitMap::new()),
            divider_hits: HitMap::new(),
            compact_left_hits: HitMap::new(),
            compact_right_hits: HitMap::new(),
            overlay_hits: HitMap::new(),
            slot_cursors: [None; SLOT_KITTY_BASES.len()],
            overlay_cursor: None,
            had_overlay: false,
            pending_thumbs: false,
            thumb_budget: None,
            canvas_cache: CanvasRasterCache::default(),
            active_slide: None,
            find_corpus: None,
            f6_locked: false,
            ko_font_checked: false,
            painted_toast: None,
            theme_picker: None,
            master_scene: None,
            master_shapes_cache: None,
            master_epoch: 0,
            temp_media_dir: None,
        };
        app.watch_source(false);
        app
    }

    pub fn blank(ko: bool, text_ui: bool) -> Result<Self> {
        Ok(Self::new(DeckSession::blank()?, ko, text_ui))
    }

    pub fn styles(&self) -> SemanticStyles {
        if self.no_color {
            return SemanticStyles::new(bitefoundry_theme::no_color());
        }
        // A theme that disagrees with `dark` gives way to the editorial pair.
        let base = builtin_theme(&self.ui.theme_id)
            .filter(|t| t.is_light() != self.ui.dark)
            .unwrap_or_else(|| {
                if self.ui.dark {
                    editorial_dark()
                } else {
                    builtin_theme("editorial-light").expect("built-in light theme")
                }
            });
        SemanticStyles::with_brand_accent(base, geom::PPTX_BRAND)
    }

    /// Switch to the built-in app theme `id`; `dark` follows it. False for an unknown id.
    pub(super) fn set_app_theme(&mut self, id: &str) -> bool {
        let Some(tokens) = builtin_theme(id) else {
            return false;
        };
        self.ui.theme_id = id.into();
        self.ui.dark = !tokens.is_light();
        true
    }

    pub(super) fn set_view_mode(&mut self, mode: ViewMode) {
        // Shape IDs of a master or layout mean other shapes on the slide.
        if matches!(mode, ViewMode::SlideSorter | ViewMode::SlideMaster)
            || self.ui.view_mode == ViewMode::SlideMaster
        {
            canvas_edit::select(self, Vec::new());
        }
        if mode == ViewMode::SlideMaster {
            let deck = self.session.deck();
            let layout = self.active_layout().map(|l| l.part_path.clone());
            self.ui.master_part =
                layout.or_else(|| Some(deck.masters().first()?.part_path.clone()));
            self.ui.active_tab = RibbonTabId::SlideMaster;
        }
        self.ui.view_mode = mode;
        self.sync_focus_context();
    }

    /// The master view's (epoch, part) while it is open.
    fn master_view_key(&self) -> Option<(u64, &String)> {
        let part = self.ui.master_part.as_ref()?;
        (self.ui.view_mode == ViewMode::SlideMaster).then_some((self.master_epoch, part))
    }

    /// Read the master view's part once per master epoch. Its scene needs the
    /// OS fonts, so only the pixel view asks for it.
    pub(super) fn prepare_master_part(&mut self, with_scene: bool) {
        let Some((epoch, part)) = self.master_view_key().map(|(e, p)| (e, p.clone())) else {
            return;
        };
        let fresh = |key: Option<(u64, &String)>| key == Some((epoch, &part));
        let deck = self.session.deck();
        if !fresh(self.master_shapes_cache.as_ref().map(|(e, p, _)| (*e, p))) {
            let shapes = crate::render::scene::read_part_shapes(deck, &part).map(|(s, _)| s);
            self.master_shapes_cache = Some((epoch, part.clone(), shapes.unwrap_or_default()));
        }
        if with_scene && !fresh(self.master_scene.as_ref().map(|(e, p, _)| (*e, p))) {
            self.ensure_system_fonts();
            self.ensure_embedded_fonts();
            let deck = self.session.deck();
            let scene = SlideScene::build_part_no_fonts(deck, &part, &mut self.fonts.fonts)
                .unwrap_or_else(|e| {
                    self.toasts.error(e.to_string());
                    SlideScene::default()
                });
            self.master_scene = Some((epoch, part, scene));
        }
    }

    fn toast_unavailable(&mut self, action: ActionId) {
        let label = action.label(self.ui.ko);
        self.toasts.info(if self.ui.ko {
            format!("{label}: 아직 사용할 수 없습니다")
        } else {
            format!("{label} is not available yet")
        });
    }

    fn preedit(&self) -> Option<String> {
        if !self.editor.composing() {
            return None;
        }
        // The editor keeps the composing syllable immediately before the byte caret.
        let text = match (&self.ui.edit_mode, &self.right_drawer) {
            (EditMode::Normal, Some(drawer)) => &drawer.query,
            (EditMode::Palette(state), _) => &state.query,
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
            let changed = self.ui.selected_slide_id != slide.slide_id;
            self.ui.selected_slide_id = slide.slide_id;
            if changed {
                review_drawer::recheck_row(self, true);
            }
            self.ui.table_cell = None;
            self.ui.notes_scroll = 0;
            self.reveal_slide(idx);
            self.ui.selected_shape_id = None;
            self.manip = DirectManipState::default();
            if let Some(show) = &mut self.ui.slideshow {
                show.slide_index = idx;
                show.overlay_dirty = true;
            }
        }
    }

    fn reveal_slide(&mut self, idx: usize) {
        let area = self.layout.filmstrip_overlay.unwrap_or(self.layout.left);
        if area.is_empty() || (!self.ui.filmstrip_open && self.layout.filmstrip_overlay.is_none()) {
            return;
        }
        let (cw, ch) = self.ui.last_cell_px;
        let deck = self.session.deck();
        let size = &deck.summary().slide_size;
        let rows = if self.text_ui {
            1
        } else {
            let gutter = (deck.slides().len().to_string().len() as u16 + 1).max(3) + 1;
            let rail = if self.layout.filmstrip_overlay.is_some() {
                0
            } else {
                self.layout.rail_cols
            };
            let width = area.width.saturating_sub(rail + gutter) as f32 * cw as f32;
            let h = width * size.cy_emu as f32 / size.cx_emu as f32;
            (h.round() / ch as f32).ceil() as usize + 1
        };
        let mut space = usize::from(area.height).saturating_sub(usize::from(self.text_ui));
        let mut first = idx;
        for slide in deck.slides()[..=idx].iter().rev() {
            let section = deck
                .sections()
                .iter()
                .find(|s| s.slide_ids.contains(&slide.slide_id));
            let header = section.is_some_and(|s| s.slide_ids.first() == Some(&slide.slide_id));
            let hidden = section.is_some_and(|s| self.ui.collapsed_sections.contains(&s.id));
            let cost = if hidden { 0 } else { rows } + usize::from(header);
            let Some(rest) = space.checked_sub(cost) else {
                break;
            };
            first = slide.index;
            space = rest;
            if first <= self.ui.filmstrip_scroll {
                break;
            }
        }
        self.ui.filmstrip_scroll = self.ui.filmstrip_scroll.clamp(first, idx);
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
            // cosmic-text cannot shape without any face, so the OS fonts load here first.
            self.ensure_system_fonts();
            self.ensure_embedded_fonts();
            let deck = self.session.deck();
            let (shapes, inherit) = deck.shapes_with_inheritance(slide_id)?;
            let scene = SlideScene::from_parts_no_fonts(
                deck,
                slide_id,
                &mut self.fonts.fonts,
                &inherit,
                &shapes,
            )?;
            self.set_scene(slide_id, scene);
        }
        Ok(&self.scene.as_ref().unwrap().2)
    }

    pub(super) fn bump_scene_gen(&mut self) {
        self.scene_gen = self.scene_gen.wrapping_add(1);
    }

    pub(super) fn set_scene(&mut self, slide_id: u32, scene: SlideScene) {
        self.scene = Some((self.deck_epoch, slide_id, scene));
        self.bump_scene_gen();
    }

    pub(super) fn clear_scene(&mut self) {
        self.scene = None;
        self.bump_scene_gen();
    }

    /// Repaint `slots` and rebuild the hit map.
    fn mark_dirty(&mut self, slots: DirtySlots) {
        self.dirty_slots |= slots;
        self.dirty_slots_recorded = true;
        self.batch_hits_dirty = true;
        self.preserve_hits = false;
    }

    /// Repaint `slots` whose hit regions stay put, unless this batch moved some.
    fn mark_dirty_preserve_hits(&mut self, slots: DirtySlots) {
        self.dirty_slots |= slots;
        self.dirty_slots_recorded = true;
        self.preserve_hits = !self.batch_hits_dirty;
    }

    fn deck_changed(&mut self, save_offset: Option<isize>) {
        self.deck_epoch += 1;
        self.master_epoch = self.master_epoch.wrapping_add(1);
        self.clear_scene();
        self.active_slide = None;
        self.find_corpus = None;
        self.bump_edit_epochs();
        self.mark_dirty(DirtySlots::ALL);
        self.save_offset = save_offset;
        self.dirty = save_offset != Some(0);
        let before = self.ui.selected_slide_id;
        self.ui.selected_slide_id = self.current_slide_id().unwrap_or(0);
        review_drawer::recheck_row(self, before != self.ui.selected_slide_id);
        self.ui.selected_shape_id = None;
        self.manip = DirectManipState::default();
        self.ui.filmstrip_scroll = self
            .ui
            .filmstrip_scroll
            .min(self.session.deck().slides().len().saturating_sub(1));
    }

    /// An edit of only slide, notes or comment parts advances those slides'
    /// epochs. Anything else, or an unknown change, advances every slide.
    fn bump_edit_epochs(&mut self) {
        let slides = self.session.deck().slides();
        let mut touched = BTreeSet::new();
        let parts = self.session.last_delta_parts();
        let local = parts.is_some_and(|parts| {
            parts.iter().all(|part| {
                let lower = part.to_ascii_lowercase();
                let mut owned = false;
                for s in slides {
                    if s.part_path == *part || s.notes_part.as_deref() == Some(part.as_str()) {
                        touched.insert(s.slide_id);
                        owned = true;
                    }
                }
                owned
                    || (lower.starts_with("ppt/notesslides/notesslide") && lower.ends_with(".xml"))
                    || (lower.starts_with("ppt/comments/") && lower.ends_with(".xml"))
            })
        });
        if local {
            for id in touched {
                self.next_slide_epoch += 1;
                self.slide_epochs.insert(id, self.next_slide_epoch);
            }
            return;
        }
        let fonts = parts.is_none_or(|parts| {
            let mut lower = parts.iter().map(|p| p.to_ascii_lowercase());
            lower.any(|p| p.contains("font") || p.ends_with("presentation.xml"))
        });
        self.media_epoch = self.media_epoch.wrapping_add(1);
        self.next_slide_epoch += 1;
        self.slide_epoch_base = self.next_slide_epoch;
        self.slide_epochs.clear();
        self.font_part_epoch = self.font_part_epoch.wrapping_add(u64::from(fonts));
    }

    pub fn apply_deck_edits(&mut self, edits: &[PptxEdit], toast_msg: Option<&str>) -> Result<()> {
        if self.apply_labeled_edits(edits, None, None)? {
            if let Some(msg) = toast_msg {
                self.toasts.success(msg);
            }
        }
        Ok(())
    }

    /// Apply `edits` as one undo step named `label`, then select slide index
    /// `select`. A protected deck asks before its protection is removed.
    pub(super) fn apply_labeled_edits(
        &mut self,
        edits: &[PptxEdit],
        label: Option<&str>,
        select: Option<usize>,
    ) -> Result<bool> {
        anyhow::ensure!(!self.read_only, "writes disabled by --read-only");
        let result = self
            .session
            .apply_edits_labeled(edits, &Default::default(), label);
        if matches!(&result, Err(OpsError::Forbidden(m)) if *m == PptxError::Protected.to_string())
        {
            self.pending_edits = Some((edits.to_vec(), label.map(str::to_owned)));
            let ko = self.ui.ko;
            let t = |en: &'static str, kr: &'static str| if ko { kr } else { en };
            let mut dialog = DialogState::confirm(
                DialogKind::SignatureMacroConsent,
                ko,
                t("Protected presentation", "보호된 프레젠테이션"),
                t(
                    "Remove the editing protection and apply this change?",
                    "편집 보호를 해제하고 변경 내용을 적용할까요?",
                ),
                t("Unprotect", "보호 해제"),
            );
            dialog.payload_tag = "unprotect".into();
            self.open_dialog(dialog);
            return Ok(false);
        }
        let changed = result?;
        self.edited(changed, select);
        Ok(changed)
    }

    /// Apply a patch built elsewhere, such as a snapshot from another deck,
    /// as one undo step. A patch cannot be replayed after the protection
    /// question, so a protected deck refuses it instead of asking.
    pub(super) fn apply_session_patch(
        &mut self,
        patch: PackagePatch,
        replay: EditReplay,
        label: Option<&str>,
    ) -> Result<bool> {
        anyhow::ensure!(!self.read_only, "writes disabled by --read-only");
        anyhow::ensure!(!self.session.is_protected(), "{}", PptxError::Protected);
        let changed = self.session.apply_patch(patch, replay, label)?;
        self.edited(changed, None);
        Ok(changed)
    }

    /// Apply a patch built here, such as a merged deck or a shape attribute,
    /// as one undo step under the same checks as [`Self::apply_session_patch`].
    pub(super) fn apply_package_patch(
        &mut self,
        patch: PackagePatch,
        replay: EditReplay,
        label: &str,
    ) -> Result<bool> {
        self.apply_session_patch(patch, replay, Some(label))
    }

    /// Set or remove attributes such as `hidden` or `name` on the `p:cNvPr`
    /// of shape `shape_id` in a slide, layout or master part, as one undo step.
    pub(super) fn patch_shape_attrs(
        &mut self,
        part_path: &str,
        shape_id: u32,
        updates: &[(&str, Option<&str>)],
        label: &str,
    ) -> Result<bool> {
        anyhow::ensure!(!self.read_only, "writes disabled by --read-only");
        let mut parts = WorkingParts::new(self.session.deck().package());
        let xml = parts.read_utf8(part_path)?;
        let root = xml_util::parse(&xml)?;
        let mut nodes = vec![&root];
        let nv = std::iter::from_fn(|| {
            let el = nodes.pop()?;
            nodes.extend(&el.children);
            Some(el)
        })
        .find(|el| el.name == "cNvPr" && el.num::<u32>("id") == Some(shape_id))
        .with_context(|| format!("Missing shape {shape_id}"))?;
        let open = nv.open(&xml);
        let mut tag = open.to_owned();
        for &(key, value) in updates {
            tag = xml_util::patch_attr(&tag, key, value)?;
        }
        let start = nv.span.start;
        let patched = xml_util::splice(&xml, vec![(start..start + open.len(), tag)])?;
        parts.stage(part_path, patched);
        let (patch, replay) = parts.into_patch_and_replay(false)?;
        self.apply_package_patch(patch, replay, label)
    }

    fn edited(&mut self, changed: bool, select: Option<usize>) {
        if changed {
            self.deck_changed(self.save_offset.filter(|n| *n >= 0).map(|n| n + 1));
        }
        if let Some(index) = select {
            self.select_slide_by_index(index);
        }
    }

    fn replace_session(&mut self, session: DeckSession) {
        self.close_drawer();
        clipboard::cancel_slide_move();
        self.ui.active_popover = None;
        self.ui.notes_scroll = 0;
        self.ui.pan_pt = [0.; 2];
        self.session = session;
        self.ui.slideshow = None;
        self.ui.filmstrip_scroll = 0;
        self.ui.selected_slide_id = 0;
        self.ui.find = Default::default();
        self.reset_session_caches();
        self.deck_changed(Some(0));
        self.watch_source(true);
    }

    /// Forget everything derived from the previous document.
    fn reset_session_caches(&mut self) {
        self.session_id = next_session_id();
        canvas_edit::clear_working();
        self.clear_scene();
        self.active_slide = None;
        self.find_corpus = None;
        self.canvas_cache.clear();
        self.thumbs.clear();
        self.media = MediaCache::new();
        self.fonts.reset_embedded_if_loaded();
        self.fonts.trim_swash();
        self.ko_font_checked = false;
        self.media_epoch = self.media_epoch.wrapping_add(1);
        self.next_slide_epoch += 1;
        self.slide_epoch_base = self.next_slide_epoch;
        self.slide_epochs.clear();
        self.font_part_epoch = self.font_part_epoch.wrapping_add(1);
        self.pending_thumbs = false;
        self.pending_save = None;
        self.pending_edits = None;
        self.pending_confirm = None;
        self.clear_hit_layers();
        self.last_paint_key = None;
        self.dirty_slots = DirtySlots::ALL;
        self.dirty_slots_recorded = false;
        self.preserve_hits = false;
        self.ui.table_cell = None;
        self.ui.table_selection = None;
        self.ui.group_edit_id = None;
        self.ui.hover = None;
        self.master_scene = None;
        self.master_shapes_cache = None;
        self.master_epoch = self.master_epoch.wrapping_add(1);
        slideshow::clear_frames();
        self.ui.view_mode = ViewMode::Normal;
        self.ui.master_part = None;
        theme_prefs::cleanup_temp_media(self);
        self.cancel_inline_edit();
    }

    fn clear_hit_layers(&mut self) {
        let extra = [
            &mut self.divider_hits,
            &mut self.compact_left_hits,
            &mut self.compact_right_hits,
            &mut self.overlay_hits,
        ];
        self.slot_hits
            .iter_mut()
            .chain(extra)
            .for_each(HitMap::clear);
        self.slot_cursors = [None; SLOT_KITTY_BASES.len()];
        self.overlay_cursor = None;
        self.had_overlay = false;
        self.hits.clear();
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
        slideshow::clear_frames();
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
            self.editor = Editor::new(self.ui.ime_hangul);
            self.ui.edit_mode = EditMode::Normal;
        }
        if action == DeleteSlide {
            let ids = canvas_edit::selection(self);
            if !ids.is_empty() {
                let slide_id = self.ui.selected_slide_id;
                let edits = ids
                    .into_iter()
                    .map(|shape_id| PptxEdit::DeleteShape { slide_id, shape_id })
                    .collect::<Vec<_>>();
                self.apply_deck_edits(&edits, None)?;
                self.ui.table_cell = None;
                return Ok(());
            }
        }
        let deck = self.session.deck();
        let slides = deck.slides();
        let idx = self.current_slide_index();
        let current = || slides.get(idx).context("No slide selected");
        if !confirmed {
            let prompt = match action {
                NewDeck | OpenDeck | Quit | ReloadDeck if self.dirty => Some(if ko {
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
            Save if self.session.path().is_some() => self.save_to(None, SaveOptions::default())?,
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
                    self.ui.table_cell = None;
                    self.deck_changed(self.save_offset.map(|n| n + step));
                    if self.current_slide_id().is_some() {
                        self.reveal_slide(self.current_slide_index());
                    }
                }
            }
            NewSlide => {
                let index = (idx + 1).min(slides.len());
                let layout_part = self.layout_for(false)?;
                self.apply_deck_edits(&[PptxEdit::AddSlide { index, layout_part }], None)?;
                self.select_slide_by_index(index);
            }
            // Selected shapes are duplicated in place; otherwise the slide.
            DuplicateSlide => clipboard::duplicate_slide_or_shapes(self)?,
            DeleteSlide => {
                let mut edits = vec![];
                if slides.len() == 1 {
                    edits.push(PptxEdit::AddSlide {
                        index: 1,
                        layout_part: self.layout_for(true)?,
                    });
                }
                edits.push(PptxEdit::DeleteSlide {
                    slide_id: current()?.slide_id,
                });
                self.apply_deck_edits(&edits, None)?;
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
            InsertTextBox | InsertRect | InsertRoundRect | InsertEllipse | InsertArrow
            | InsertConnector => self.insert(action)?,
            InsertTable | InsertChart | InsertPicture | InsertHyperlink | EditChartData
            | ReplacePicture | CropPicture => popovers::open_dialog(self, action)?,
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
            ToggleTheme => {
                let id = if self.ui.dark {
                    "editorial-light"
                } else {
                    "editorial-dark"
                };
                self.set_app_theme(id);
                theme_prefs::update_and_save(self, |p| p.theme_id = id.into());
            }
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
            ToggleFilmstrip if !self.text_ui && (1..90).contains(&self.layout.top.width) => {
                self.ui.compact_filmstrip_open = !self.ui.compact_filmstrip_open;
            }
            ToggleFilmstrip => self.ui.filmstrip_open = !self.ui.filmstrip_open,
            ToggleNotes => self.begin_inline(current()?.slide_id, EditNotes)?,
            ToggleNotesPane => self.ui.notes_open = !self.ui.notes_open,
            ToggleTextUi if self.no_color => self.toasts.info(if ko {
                "NO_COLOR 설정으로 텍스트 보기를 사용합니다"
            } else {
                "NO_COLOR uses text view"
            }),
            ToggleTextUi if self.text_ui && self.f6_locked => self.toasts.info(if ko {
                "하프블록 터미널은 텍스트 보기를 사용합니다"
            } else {
                "Halfblock uses text view"
            }),
            ToggleTextUi => self.text_ui = !self.text_ui,
            ZoomIn | ZoomOut | ZoomFit => {
                self.ui.pan_pt = [0.; 2];
                self.ui.zoom_fit = action == ZoomFit;
                self.ui.zoom = match action {
                    ZoomIn => self.ui.zoom + 0.1,
                    ZoomOut => (self.ui.zoom - 0.1).max(0.1),
                    _ => 1.,
                };
            }
            // The UI language only. Shift+Space switches the Hangul IME.
            ToggleLang => {
                self.ui.ko = !ko;
                theme_prefs::update_and_save(self, |p| p.ko = !ko);
                if let (EditMode::InlineText { label, .. }, Some(target)) =
                    (&mut self.ui.edit_mode, &self.inline_target)
                {
                    *label = target.action.label(self.ui.ko).into();
                }
            }
            ToggleIme => self.toggle_ime(),
            OpenPalette => {
                self.editor.flush();
                self.ui.edit_mode = EditMode::Palette(PaletteState::new(
                    action.label(ko),
                    actions::palette_entries(ko),
                ))
            }
            OpenHelp => {
                self.ui.help_scroll = 0;
                self.ui.edit_mode = EditMode::Help;
            }
            FontFamily => self.toggle_menu(RibbonPopover::FontPicker),
            ShapeFill => self.toggle_menu(RibbonPopover::ColorPicker(ColorTarget::Fill)),
            ShapeOutline => self.toggle_menu(RibbonPopover::ColorPicker(ColorTarget::Outline)),
            TextColor => self.toggle_menu(RibbonPopover::ColorPicker(ColorTarget::Text)),
            LayoutGallery => self.toggle_menu(RibbonPopover::LayoutGallery),
            ThemeGallery => self.toggle_menu(RibbonPopover::ThemeGallery),
            ShapeGallery => self.toggle_menu(RibbonPopover::ShapeGallery),
            ArrangeMenu => self.toggle_menu(RibbonPopover::ArrangeMenu),
            FontSize => self.toggle_menu(RibbonPopover::FontSizePicker),
            FontSizeUp | FontSizeDown | ToggleBold | ToggleItalic | ToggleUnderline
            | ToggleStrikethrough | ToggleSubscript | ToggleSuperscript | ClearFormatting
            | ToggleBullets | CycleAlign => {
                use format_drawer::TextFormatPatch::*;
                let style = chrome::selected_style(&self.frame_view()).unwrap_or_default();
                let size = style.size_100pt.unwrap_or(1800);
                let patch = match action {
                    ToggleBold => Bold(!style.bold.unwrap_or(false)),
                    ToggleItalic => Italic(!style.italic.unwrap_or(false)),
                    ToggleUnderline => {
                        Underline(style.underline.as_deref().is_none_or(|u| u == "none"))
                    }
                    ToggleStrikethrough => {
                        Strikethrough(style.strike.as_deref().is_none_or(|s| s == "noStrike"))
                    }
                    ToggleSubscript => Subscript(style.baseline_pct.unwrap_or(0) >= 0),
                    ToggleSuperscript => Superscript(style.baseline_pct.unwrap_or(0) <= 0),
                    ActionId::ClearFormatting => ClearFormatting,
                    ToggleBullets => Bullets(!matches!(
                        style.bullet,
                        Some(BulletSpec::Char(_) | BulletSpec::AutoNum { .. })
                    )),
                    CycleAlign => Align(match style.align.unwrap_or(TextAlign::Left) {
                        TextAlign::Left => TextAlign::Center,
                        TextAlign::Center => TextAlign::Right,
                        _ => TextAlign::Left,
                    }),
                    FontSizeDown => Size(size.saturating_sub(100).max(100)),
                    _ => Size(size.saturating_add(100)),
                };
                format_drawer::apply_text_format(self, patch)?;
            }
            ToggleFormatDrawer => self.toggle_drawer(DrawerKind::Format),
            ToggleFilesDrawer => self.toggle_drawer(DrawerKind::Files),
            ToggleReviewDrawer => self.toggle_drawer(DrawerKind::Review),
            ToggleAuditDrawer => self.toggle_drawer(DrawerKind::Audit),
            ExportPdf | ExportPng | ExportMarkdown | PrintDeck => {
                anyhow::ensure!(!self.read_only, "writes disabled by --read-only");
                export_dialog::open(self, action);
            }
            ReloadDeck => self.reload_deck()?,
            DocProperties | SanitizeDeck | SlideSize | HeaderFooter | EditSizePos => {
                let dialog = self.build_dialog(action)?;
                self.open_dialog(dialog);
            }
            InsertTableGrid if self.text_ui => popovers::open_dialog(self, InsertTable)?,
            InsertTableGrid => self.toggle_menu(RibbonPopover::TableGridPicker { hover: (0, 0) }),
            // Dialogs the format and export modules build.
            ExportHtml | ExportSvg | ImportMarkdown | FillTemplate | FormatBackground => {
                popovers::open_dialog(self, action)?
            }
            PasteSpecial => self.toggle_menu(RibbonPopover::PasteSpecialMenu),
            TableStyleGallery => self.toggle_menu(RibbonPopover::TableStylePicker),
            // A second press puts the brush down; a double click locks it (input).
            FormatPainter if self.ui.format_painter != FormatPainterMode::Off => {
                self.ui.format_painter = FormatPainterMode::Off
            }
            FormatPainter => canvas_edit::capture_format(self, false)?,
            FindText | ReplaceText => {
                let find = &mut self.ui.find;
                find.open = true;
                find.focused = true;
                find.replace_open = action == ReplaceText;
                find.focus_replace = false;
                self.editor.flush();
                self.editor.caret = find.query.len();
                self.find_refresh();
            }
            SelectAll => {
                let ids: Vec<u32> = deck
                    .shapes(current()?.slide_id)?
                    .iter()
                    .map(|s| s.id)
                    .collect();
                canvas_edit::select(self, ids);
            }
            RemoveHyperlink => {
                let shape_id = self
                    .ui
                    .selected_shape_id
                    .context("Select a shape with text")?;
                let edit = PptxEdit::SetHyperlink {
                    slide_id: current()?.slide_id,
                    shape_id,
                    paragraph: 0,
                    run: 0,
                    action: None,
                };
                canvas_edit::apply(self, &[edit], canvas_edit::selection(self))?;
            }
            ToggleSnap => {
                let on = !self.ui.snap_enabled;
                self.ui.snap_enabled = on;
                theme_prefs::update_and_save(self, |p| p.snap_enabled = on);
            }
            ToggleRibbonCollapse => self.ui.ribbon_collapsed = !self.ui.ribbon_collapsed,
            ToggleKeyTips => {
                self.ui.keytips_open = !self.ui.keytips_open;
                self.ui.keytip_prefix = None;
            }
            OpenHyperlink => popovers::open_selected_hyperlink(self)?,
            TableInsertRow | TableDeleteRow | TableInsertCol | TableDeleteCol | TableMergeCells
            | TableUnmergeCells => self.table_command(action)?,
            // Paragraph, frame, clipboard and arrange commands the canvas module owns.
            ToggleNumbering | IndentIncrease | IndentDecrease | FlipH | FlipV | Rotate90Cw
            | Rotate90Ccw | ToggleLock | Copy | Cut | Paste | GroupShapes | UngroupShapes
            | BringForward | SendBackward | BringToFront | SendToBack | AlignLeft | AlignCenter
            | AlignRight | AlignTop | AlignMiddle | AlignBottom | DistributeH | DistributeV => {
                canvas_edit::perform_action(self, action)?
            }
            ViewNormal | ViewSlideSorter | ViewSlideMaster | ViewFocus | CloseMasterView => self
                .set_view_mode(match action {
                    ViewSlideSorter => ViewMode::SlideSorter,
                    ViewSlideMaster => ViewMode::SlideMaster,
                    ViewFocus => ViewMode::Focus,
                    _ => ViewMode::Normal,
                }),
            ToggleRulers | ToggleGridlines | ToggleGuides => {
                let (on, en, kr) = match action {
                    ToggleRulers => {
                        self.ui.show_rulers = !self.ui.show_rulers;
                        (self.ui.show_rulers, "Rulers", "눈금자")
                    }
                    ToggleGridlines => {
                        self.ui.show_gridlines = !self.ui.show_gridlines;
                        (self.ui.show_gridlines, "Gridlines", "눈금선")
                    }
                    _ => {
                        self.ui.show_guides = !self.ui.show_guides;
                        (self.ui.show_guides, "Guides", "안내선")
                    }
                };
                if self.text_ui {
                    self.toasts.info(if self.ui.ko {
                        let state = if on { "켬" } else { "끔" };
                        format!("{kr}: {state} (픽셀 보기 F6에서 표시)")
                    } else {
                        let state = if on { "on" } else { "off" };
                        format!("{en}: {state} (visible in Pixel View, F6)")
                    });
                }
                theme_prefs::update_and_save(self, |p| match action {
                    ToggleRulers => p.show_rulers = on,
                    ToggleGridlines => p.show_gridlines = on,
                    _ => p.show_guides = on,
                });
            }
            ToggleMouseCapture => {
                let on = !self.ui.mouse_capture;
                self.ui.mouse_capture = on;
                theme_prefs::update_and_save(self, |p| p.mouse_capture = on);
            }
            ToggleSelectionPane => self.toggle_drawer(DrawerKind::Selection),
            ToggleTransitionsDrawer => self.toggle_drawer(DrawerKind::Transitions),
            ToggleAnimationsDrawer => self.toggle_drawer(DrawerKind::Animations),
            MasterEditBackground
            | MasterRenameLayout
            | MasterInsertPlaceholder
            | MasterInsertShape
            | AddSection
            | RenameSection
            | DeleteSection
            | ToggleSectionCollapse => {
                if !selection_pane::handle_action(self, action)? {
                    self.toast_unavailable(action);
                }
            }
            OpenThemePicker | OpenPreferences | DrawSelect | DrawPen | DrawHighlighter
            | DrawEraser | DrawColor | TransitionNone | TransitionFade | TransitionPush
            | TransitionWipe | TransitionMorph | TransitionApplyAll | AddAnimation | AnimMoveUp
            | AnimMoveDown | AnimDelete | MergeDeck | DiffDeck | SplitDeck | EditThemeVariant
            | InsertMedia | ManageCustomShows | PlayCustomShow => {
                if !theme_prefs::handle_action(self, action)? {
                    self.toast_unavailable(action);
                }
            }
        }
        Ok(())
    }

    fn active_layout(&self) -> Option<&LayoutInfo> {
        let deck = self.session.deck();
        let path = deck
            .slides()
            .get(self.current_slide_index())?
            .layout_part
            .as_ref()?;
        deck.layouts().iter().find(|l| &l.part_path == path)
    }

    fn layout_for(&self, title: bool) -> Result<String> {
        let active = self.active_layout();
        let layouts = self.session.deck().layouts();
        layouts
            .iter()
            .filter(|l| active.is_none_or(|a| a.master_part == l.master_part))
            .min_by_key(|layout| {
                let has = |kinds: &[&str]| {
                    layout
                        .placeholders
                        .iter()
                        .any(|p| kinds.contains(&p.placeholder.kind.as_str()))
                };
                let kind = layout.kind.as_deref().unwrap_or_default();
                let named = layout.name.as_deref().unwrap_or_default();
                if title {
                    return if kind == "title" || named == "Title" {
                        0
                    } else if has(&["ctrTitle", "subTitle"]) {
                        1
                    } else {
                        2
                    };
                }
                if named == "TitleAndContent" || matches!(kind, "obj" | "objTx") {
                    0
                } else if has(&["title", "ctrTitle"])
                    && has(&["obj", "objTx", "body"])
                    && kind != "secHead"
                {
                    1
                } else if has(&["obj", "objTx"]) {
                    2
                } else {
                    3
                }
            })
            .context("Deck has no layout")
            .map(|l| l.part_path.clone())
    }

    fn toggle_menu(&mut self, menu: RibbonPopover) {
        self.ui.active_popover = (self.ui.active_popover != Some(menu)).then_some(menu);
        // The text UI lists every popover in one column.
        self.ui.popover_cols = if self.text_ui {
            1
        } else {
            chrome::popover_columns(menu)
        };
        self.ui.popover_selected = if menu == RibbonPopover::FontSizePicker {
            chrome::font_sizes(&self.frame_view()).1
        } else {
            0
        };
    }

    fn menu_items(&self) -> Vec<chrome::Choice> {
        chrome::popover_items(
            &self.frame_view(),
            &self.hits,
            (!self.text_ui).then_some(&self.fonts.fonts),
        )
    }

    fn choose(&mut self, index: usize) -> Result<()> {
        use chrome::Choice;
        use format_drawer::{
            apply_shape_format, apply_text_format, ShapeFormatPatch as Shape,
            TextFormatPatch as Text,
        };
        let choice = self.menu_items().into_iter().nth(index);
        let menu = self.ui.active_popover.take();
        let slide_id = self.ui.selected_slide_id;
        match choice.context("Missing menu item")? {
            Choice::Action(a)
                if matches!(menu, Some(RibbonPopover::ContextMenu { .. }))
                    && !chrome::menu_enabled(self.read_only, a) =>
            {
                anyhow::bail!("writes disabled by --read-only")
            }
            Choice::Action(a) => self.execute(a, false)?,
            Choice::ShapePreset(preset) => self.insert_preset(preset)?,
            Choice::TableStyle(i) => popovers::choose_table_style(self, i)?,
            Choice::Paste(i) => popovers::paste_special(self, i)?,
            Choice::Layout(i) => {
                let layout_part = self.session.deck().layouts()[i].part_path.clone();
                self.apply_deck_edits(
                    &[PptxEdit::SetSlideLayout {
                        slide_id,
                        layout_part,
                    }],
                    None,
                )?;
            }
            Choice::Theme(i) => {
                let master_part = self
                    .active_layout()
                    .context("Missing slide master")?
                    .master_part
                    .clone();
                self.apply_deck_edits(
                    &[PptxEdit::ApplyTheme {
                        master_part,
                        theme_xml: builtin_themes()[i].1.into(),
                    }],
                    None,
                )?;
            }
            Choice::FontSize(sz) => apply_text_format(self, Text::Size(sz))?,
            Choice::Font(font) => apply_text_format(self, Text::Font(font))?,
            Choice::Color(rgb) => {
                if let Some(rgb) = rgb {
                    popovers::record_recent_color(self, rgb);
                }
                let fill = rgb.map_or(FillSpec::None, solid);
                match menu {
                    Some(RibbonPopover::ColorPicker(ColorTarget::Fill)) => {
                        apply_shape_format(self, Shape::Fill(fill))?
                    }
                    Some(RibbonPopover::ColorPicker(ColorTarget::Outline)) => {
                        apply_shape_format(self, Shape::Outline(fill))?
                    }
                    _ => apply_text_format(self, Text::Color(rgb))?,
                }
            }
        }
        Ok(())
    }

    fn toggle_drawer(&mut self, kind: DrawerKind) {
        let previous = self.right_drawer.take();
        self.close_drawer();
        self.drawer_focus = true;
        if matches!(self.ui.edit_mode, EditMode::Normal) {
            self.editor = Editor::new(self.ui.ime_hangul);
        }
        if previous.as_ref().is_none_or(|d| d.kind != kind) {
            self.right_drawer = Some(RightDrawerState {
                kind,
                width: previous.and_then(|d| d.width),
                ..Default::default()
            });
            if kind == DrawerKind::Files {
                review_drawer::populate_files(self);
            }
        }
    }

    fn saved(&mut self) {
        self.dirty = false;
        self.save_offset = Some(0);
        self.pending_save = None;
        self.watch_source(false);
        // The title, badges and the Files drawer's recent list can change.
        self.mark_dirty(DirtySlots::TOP | DirtySlots::STATUS | DirtySlots::RIGHT_DRAWER);
        self.toasts.success(if self.ui.ko {
            "저장했습니다"
        } else {
            "Saved"
        });
    }

    fn begin_input(&mut self, mode: EditMode, draft: String) {
        self.leave_drawer();
        self.editor = Editor::new(self.ui.ime_hangul);
        self.editor.caret = draft.len();
        self.draft = draft;
        self.ui.edit_mode = mode;
    }

    fn begin_inline(&mut self, slide_id: u32, action: ActionId) -> Result<()> {
        use ActionId::*;
        anyhow::ensure!(!self.read_only, "writes disabled by --read-only");
        // Live previews of the draft shape text only run in pixel mode.
        if !self.text_ui {
            self.ensure_system_fonts();
        }
        let deck = self.session.deck();
        let is_notes = action == EditNotes;
        let (shape_id, original) = if is_notes {
            let notes = deck.notes(slide_id)?.map(|n| n.body).unwrap_or_default();
            self.ui.notes_open = true;
            self.ui.notes_scroll = 0;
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
                            _ => matches!(p.kind.as_str(), "body" | "obj" | "objTx" | "subTitle"),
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
        canvas_edit::select(self, shape_id);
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
            self.submit_input().map(|()| {
                // A save can stop to ask about an overwrite. Keep that question open.
                let dialog = matches!(self.ui.edit_mode, EditMode::Dialog(_))
                    .then(|| std::mem::replace(&mut self.ui.edit_mode, EditMode::Normal));
                self.cancel_inline_edit();
                if let Some(mode) = dialog {
                    self.ui.edit_mode = mode;
                }
            })
        };
        if let Err(err) = result {
            self.toasts.error(err.to_string());
            return false;
        }
        // A question about an overwrite or protection is still open: nothing is committed yet.
        !matches!(self.ui.edit_mode, EditMode::Dialog(_))
    }

    fn submit_input(&mut self) -> Result<()> {
        match self.ui.edit_mode {
            EditMode::InsertPicturePath => self.insert(ActionId::InsertPicture)?,
            EditMode::InsertLinkUrl => {
                let value = self.draft.trim();
                let slides = self.session.deck().slides();
                let action = if let Some(raw) = value.strip_prefix("#slide:") {
                    let id: u32 = raw.parse().context("Expected #slide:<id>")?;
                    anyhow::ensure!(slides.iter().any(|s| s.slide_id == id), "Slide not found");
                    HyperlinkAction::SlideJump {
                        rel_id: String::new(),
                        target_slide_id: id,
                    }
                } else if let Ok(number) = value.parse::<usize>() {
                    let slide = slides
                        .iter()
                        .find(|s| s.index + 1 == number)
                        .context("Slide not found")?;
                    HyperlinkAction::SlideJump {
                        rel_id: String::new(),
                        target_slide_id: slide.slide_id,
                    }
                } else {
                    anyhow::ensure!(
                        ["https://", "http://", "mailto:"].iter().any(|prefix| value
                            .strip_prefix(prefix)
                            .is_some_and(|s| !s.is_empty()))
                            && !value.contains(char::is_whitespace),
                        "Enter a URL, slide number or #slide:<id>"
                    );
                    HyperlinkAction::External(value.into())
                };
                canvas_edit::apply(
                    self,
                    &[PptxEdit::SetHyperlink {
                        slide_id: self.ui.selected_slide_id,
                        shape_id: self
                            .ui
                            .selected_shape_id
                            .context("Select a shape with text")?,
                        paragraph: 0,
                        run: 0,
                        action: Some(action),
                    }],
                    canvas_edit::selection(self),
                )?;
            }
            EditMode::OpenPath | EditMode::SaveAs => {
                let path = self.scope.resolve(&self.draft)?;
                if matches!(self.ui.edit_mode, EditMode::OpenPath) {
                    self.replace_session(DeckSession::open(path)?);
                } else {
                    self.save_to(Some(path), SaveOptions::default())?;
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
                    let title = action == ActionId::EditTitle;
                    let matches_kind = |kind: &str| {
                        if title {
                            matches!(kind, "title" | "ctrTitle")
                        } else {
                            matches!(kind, "body" | "subTitle" | "obj" | "objTx")
                        }
                    };
                    let guide = if self.text_ui {
                        self.unused_placeholder(slide_id, matches_kind)
                    } else {
                        self.ensure_scene(slide_id)?
                            .placeholder_guides
                            .iter()
                            .find(|g| matches_kind(&g.kind))
                            .cloned()
                    };
                    if let Some(ref g) = guide {
                        PptxEdit::AddShape {
                            slide_id,
                            shape: Box::new(canvas_edit::placeholder(g, text)),
                        }
                    } else {
                        let xfrm = placement(&self.session.deck().summary().slide_size, action);
                        add_shape(slide_id, xfrm, action, text)
                    }
                };
                self.apply_deck_edits(&[edit], None)?;
            }
            _ => {}
        }
        Ok(())
    }

    pub fn cancel_inline_edit(&mut self) {
        self.ui.active_popover = None;
        self.clear_inline_state();
        self.editor = Editor::new(self.ui.ime_hangul);
        self.draft.clear();
        self.inline_target = None;
        self.pending_confirm = None;
        self.ui.edit_mode = EditMode::Normal;
    }

    pub(super) fn clear_inline_state(&mut self) {
        self.manip.text_draft = None;
        self.clear_scene();
    }
}

impl StudioApp {
    fn prepare_layout(&mut self, area: Rect, cell: (u16, u16)) {
        self.sync_focus_context();
        let layout = StudioLayout::with_drawer(area, &self.ui, self.right_drawer.as_ref());
        let changed = self.layout.left != layout.left || self.ui.last_cell_px != cell;
        self.ui.last_cell_px = cell;
        self.layout = layout;
        if changed && self.current_slide_id().is_some() {
            self.reveal_slide(self.current_slide_index());
        }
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
        if !self.ui.zoom_fit && self.ui.slideshow.is_none() {
            let scale = self.viewport.scale_px_per_pt;
            self.viewport.slide_rect_px[0] -= self.ui.pan_pt[0] * scale;
            self.viewport.slide_rect_px[1] -= self.ui.pan_pt[1] * scale;
        }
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
        self.paint_internal(compositor, proto, cell, area, DirtySlots::ALL, None, true)
    }

    /// Paint the dirty `slots`. A new size, cell, protocol, theme, language, mode
    /// or layout repaints every slot. Other slots keep their pixels, hits and caret.
    #[allow(clippy::too_many_arguments)]
    fn paint_internal(
        &mut self,
        compositor: &mut StudioCompositor,
        proto: TerminalImageProtocol,
        cell: (u16, u16),
        area: Rect,
        mut slots: DirtySlots,
        thumb_budget: Option<usize>,
        force_layout: bool,
    ) -> Option<Option<(u16, u16)>> {
        if area.is_empty() || cell.0 == 0 || cell.1 == 0 {
            return None;
        }
        if let Err(e) = self.require_fonts() {
            self.toasts.error(e.to_string());
            return None;
        }
        let fg = self.fonts.font_gen();
        let fonts_ref = &mut self.fonts;
        self.media.sync_fonts(fg, || fonts_ref.shared_db());
        self.protocol = proto;
        self.thumb_budget = thumb_budget;
        self.pending_thumbs = false;
        self.prepare_layout(area, cell);
        self.prepare_active_slide();
        let layout = self.layout;
        let show = self.ui.slideshow.is_some();
        let key = PaintKey {
            area,
            cell,
            protocol: proto,
            ko: self.ui.ko,
            dark: self.ui.dark,
            no_color: self.no_color,
            slideshow: show,
            layout,
            view_mode: self.ui.view_mode,
            theme_hash: geom::hash_of(&self.ui.theme_id),
            show_rulers: self.ui.show_rulers,
            show_gridlines: self.ui.show_gridlines,
            show_guides: self.ui.show_guides,
            master_part_hash: geom::hash_of(&self.ui.master_part),
        };
        let rects = [
            layout.top,
            layout.left,
            layout.canvas,
            layout.notes,
            layout.status,
            layout.right_drawer,
            layout.find_bar,
        ];
        if force_layout
            || self.last_paint_key != Some(key)
            || (0..rects.len()).any(|i| compositor.region(i).rect != rects[i])
        {
            slots = DirtySlots::ALL;
        }
        let full = slots == DirtySlots::ALL;
        if full {
            self.last_paint_key = None;
            let p = self.palette();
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
            self.last_paint_key = Some(key);
            self.clear_hit_layers();
        }
        let base = full || slots.intersects(DirtySlots::BASE);
        if base && (show || full || slots.contains(DirtySlots::CANVAS)) {
            if let Some(id) = self.current_slide_id() {
                if let Err(e) = self.ensure_scene(id) {
                    self.toasts.error(e.to_string());
                    return None;
                }
            }
        }
        self.prepare_master_part(base);
        let view = frame_view!(self);
        let StudioFonts { fonts, swash, .. } = &mut self.fonts;
        if show {
            compositor.reset_overlays();
            let canvas = compositor.region_mut(SLOT_CANVAS);
            if base {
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
            self.finish_paint();
            return Some(None);
        }

        // An edit on the canvas may change what the status bar says.
        if view.toast != self.painted_toast {
            slots |= DirtySlots::STATUS;
            self.painted_toast = view.toast.clone();
        }
        let top_overlay = self.ui.active_popover.is_some()
            || !matches!(
                self.ui.edit_mode,
                EditMode::Normal | EditMode::InlineText { .. }
            );
        let any_overlay = top_overlay
            || layout.filmstrip_overlay.is_some()
            || layout.right_drawer_overlay.is_some();
        // A draft does not change hit geometry. Keep the live map, including
        // the z-order of a compact filmstrip over the notes pane.
        let keep_hits = !full
            && (self.preserve_hits || slots == DirtySlots::NOTES)
            && any_overlay == self.had_overlay;
        let mut scratch = HitMap::new();
        for slot in 0..SLOT_KITTY_BASES.len() {
            let region = compositor.region_mut(slot);
            if region.rect.is_empty() || !slots.contains(DirtySlots::from_slot(slot)) {
                continue;
            }
            let hits = hit_target(keep_hits, &mut scratch, &mut self.slot_hits[slot]);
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
            let cursor = match slot {
                SLOT_LEFT => {
                    self.pending_thumbs |= filmstrip::paint_left_budgeted(
                        &view,
                        &mut self.thumbs,
                        &mut self.media,
                        fonts,
                        swash,
                        &mut surf,
                        hits,
                        self.thumb_budget,
                    );
                    None
                }
                SLOT_CANVAS
                    if matches!(
                        view.ui.view_mode,
                        ViewMode::SlideSorter | ViewMode::SlideMaster
                    ) =>
                {
                    let mut ctx = DrawCtx {
                        surf: &mut surf,
                        palette: &view.palette,
                        fonts,
                        swash,
                    };
                    self.pending_thumbs |= selection_pane::paint_view_canvas(
                        &view,
                        &mut ctx,
                        &mut self.thumbs,
                        &mut self.media,
                        hits,
                        self.thumb_budget,
                    );
                    None
                }
                SLOT_CANVAS => {
                    if let Some(scene) = view.scene {
                        let cursor = canvas_edit::paint_canvas_stage_cached(
                            &view,
                            scene,
                            &mut self.media,
                            fonts,
                            swash,
                            &mut self.canvas_cache,
                            &mut surf,
                            hits,
                        );
                        let mut ctx = DrawCtx {
                            surf: &mut surf,
                            palette: &view.palette,
                            fonts,
                            swash,
                        };
                        review_drawer::paint_comment_pins(&view, &mut ctx, hits);
                        cursor
                    } else {
                        surf.clear(view.palette.desk_bg);
                        None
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
                            paint_drawer(&view, &mut ctx, hits, layout.right_drawer);
                            None
                        }
                        SLOT_TOP => {
                            chrome::paint_top(&view, &mut ctx, hits);
                            None
                        }
                        SLOT_NOTES => notes_pane::paint_notes(&view, &mut ctx, hits),
                        SLOT_STATUS => {
                            chrome::paint_status(&view, &mut ctx, hits);
                            None
                        }
                        SLOT_FIND => chrome::paint_find_bar(&view, &mut ctx, hits),
                        _ => unreachable!(),
                    }
                }
            };
            self.slot_cursors[slot] = cursor;
        }
        if full {
            push_divider_hits(&layout, &mut self.divider_hits);
        }
        if full || slots.contains(DirtySlots::OVERLAY) || any_overlay || self.had_overlay {
            compositor.reset_overlays();
            if !keep_hits {
                self.compact_left_hits.clear();
                self.compact_right_hits.clear();
                self.overlay_hits.clear();
            }
            let mut top_cursor = None;
            if let Some(strip) = layout.filmstrip_overlay {
                let hits = hit_target(keep_hits, &mut scratch, &mut self.compact_left_hits);
                compositor
                    .composite_overlay(strip, |mut surf| {
                        self.pending_thumbs |= filmstrip::paint_filmstrip_overlay_budgeted(
                            &view,
                            &mut self.thumbs,
                            &mut self.media,
                            fonts,
                            swash,
                            &mut surf,
                            hits,
                            self.thumb_budget,
                        );
                    })
                    .then_some(())?;
            }
            if let Some(rect) = layout.right_drawer_overlay {
                let hits = hit_target(keep_hits, &mut scratch, &mut self.compact_right_hits);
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
            if !keep_hits {
                self.hits.clear();
                for map in self.slot_hits.iter().chain([
                    &self.divider_hits,
                    &self.compact_left_hits,
                    &self.compact_right_hits,
                ]) {
                    for &(rect, hit) in map.entries() {
                        self.hits.push(rect, hit);
                    }
                }
            }
            if top_overlay {
                let base_hits = &self.hits;
                let ov_rect =
                    chrome::overlay_bounds(&view, area, base_hits, Some(fonts)).unwrap_or(area);
                if !ov_rect.is_empty() {
                    let hits = hit_target(keep_hits, &mut scratch, &mut self.overlay_hits);
                    let media = &mut self.media;
                    compositor
                        .composite_overlay(ov_rect, |mut surf| {
                            let mut slot = chrome::Slot {
                                area: ov_rect,
                                surf: &mut surf,
                                fonts,
                                swash,
                                hits,
                            };
                            slot.tile(&view, ov_rect, |bar| {
                                top_cursor = match &view.ui.edit_mode {
                                    EditMode::Export(state) => export_dialog::paint_with_media(
                                        &view, state, media, bar.ctx, bar.hits,
                                    ),
                                    EditMode::ThemePicker => theme_prefs::paint_theme_picker_pixel(
                                        &view, area, bar.ctx, bar.hits,
                                    ),
                                    EditMode::Dialog(state) => dialogs::paint_dialog_pixel(
                                        bar.ctx,
                                        area,
                                        view.cell_px,
                                        &view.palette,
                                        state,
                                        view.editor,
                                        bar.hits,
                                    ),
                                    _ => chrome::paint_modal_overlay_in(
                                        &view,
                                        area,
                                        ov_rect,
                                        Some(base_hits),
                                        bar.ctx,
                                        bar.hits,
                                    ),
                                };
                            });
                        })
                        .then_some(())?;
                }
            }
            self.overlay_cursor = top_cursor;
            if !keep_hits {
                for &(rect, hit) in self.overlay_hits.entries() {
                    self.hits.push(rect, hit);
                }
            }
        } else if !keep_hits {
            self.hits.clear();
            for map in self.slot_hits.iter().chain([
                &self.divider_hits,
                &self.compact_left_hits,
                &self.compact_right_hits,
                &self.overlay_hits,
            ]) {
                for &(rect, hit) in map.entries() {
                    self.hits.push(rect, hit);
                }
            }
        }
        self.had_overlay = any_overlay;
        let cursor = if top_overlay {
            self.overlay_cursor
        } else {
            self.slot_cursors[SLOT_FIND]
                .or(self.slot_cursors[SLOT_NOTES])
                .or(self.slot_cursors[SLOT_CANVAS])
        };
        self.finish_paint();
        Some(cursor)
    }

    /// Reset the per-frame dirty state; a frame with skipped thumbnails asks for another.
    fn finish_paint(&mut self) {
        self.dirty_slots_recorded = false;
        self.preserve_hits = false;
        self.batch_hits_dirty = false;
        self.dirty_slots = if !self.pending_thumbs {
            DirtySlots::NONE
        } else if self.layout.filmstrip_overlay.is_some() {
            DirtySlots::OVERLAY
        } else {
            DirtySlots::LEFT
        };
    }

    /// Load `p:embeddedFontLst` once per session/font-part epoch after OS fonts load.
    pub(super) fn ensure_embedded_fonts(&mut self) {
        let key = (self.session_id, self.font_part_epoch);
        if !self.fonts.is_system_loaded() || self.fonts.embedded_for == Some(key) {
            return;
        }
        self.fonts.embedded_for = Some(key);
        let deck = self.session.deck();
        if deck.embedded_fonts().unwrap_or_default().is_empty() {
            return;
        }
        let loaded = load_embedded_fonts(deck, self.fonts.fonts.db_mut())
            .into_iter()
            .any(|r| matches!(r.status, EmbeddedFontStatus::Loaded(_)));
        if loaded {
            self.fonts.embedded_loaded = true;
            self.fonts.bump_font_gen();
            self.canvas_cache.clear();
            self.thumbs.clear();
            self.clear_scene();
        }
    }

    fn unused_placeholder(
        &self,
        slide_id: u32,
        matches_kind: impl Fn(&str) -> bool,
    ) -> Option<PlaceholderGuide> {
        let deck = self.session.deck();
        let (_, inherit) = deck.shapes_with_inheritance(slide_id).ok()?;
        let layout = deck
            .layouts()
            .iter()
            .find(|l| Some(&l.part_path) == inherit.layout_part.as_ref())?;
        let slot = layout.placeholders.iter().find(|s| {
            matches_kind(&s.placeholder.kind)
                && !inherit
                    .placeholders
                    .iter()
                    .any(|p| p.layout.as_ref() == Some(&s.placeholder))
        })?;
        let t = slot.effective_xfrm.or(slot.raw_xfrm)?;
        Some(PlaceholderGuide {
            kind: slot.placeholder.kind.clone(),
            idx: slot.placeholder.idx,
            rect_pt: [t.off_x, t.off_y, t.ext_cx, t.ext_cy].map(|v| v as f32 / 12700.),
        })
    }

    /// Pixel painting needs the OS fonts. A scene shaped without them is rebuilt.
    pub(super) fn ensure_system_fonts(&mut self) {
        if self.fonts.ensure_system_loaded() {
            self.ko_font_checked = false;
            self.clear_scene();
        }
    }

    /// Load the fonts, or say how to get some when there is none: shaping any text, the
    /// studio's own labels included, panics without a face.
    fn require_fonts(&mut self) -> Result<()> {
        self.ensure_system_fonts();
        self.ensure_embedded_fonts();
        if self.fonts.fonts.db().is_empty() {
            return Err(PptxError::Unsupported(NO_FONTS.into()).into());
        }
        Ok(())
    }

    /// Warn once when no installed font can shape Hangul.
    fn check_korean_font(&mut self) {
        let shapes = self.fonts.is_system_loaded() && !self.fonts.fonts.db().is_empty();
        if !self.ui.ko || self.ko_font_checked || !shapes {
            return;
        }
        self.ko_font_checked = true;
        if !shapes_hangul(&mut self.fonts.fonts) {
            self.toasts
                .warn("No Korean font found — install fonts-noto-cjk or press F6 for Text View");
        }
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

    pub fn draw_text(&mut self, frame: &mut ratatui::Frame<'_>) -> Result<()> {
        self.hits.clear();
        // The text view rebuilt the hit map, so the next pixel frame repaints every slot.
        self.last_paint_key = None;
        self.pending_thumbs = false;
        let mut show = self.ui.slideshow.is_some();
        if let Some(id) = self.current_slide_id().filter(|_| show) {
            let fonts = if self.text_ui {
                Ok(())
            } else {
                self.require_fonts()
            };
            if let Err(e) = fonts.and_then(|_| self.ensure_scene(id).map(drop)) {
                // Leaving the show keeps the open deck and its edits.
                self.exit_slideshow();
                self.toasts.error(e.to_string());
                show = false;
            }
        }
        self.prepare_layout(frame.area(), (1, 2));
        self.prepare_active_slide();
        self.prepare_master_part(false);
        let view = frame_view!(self);
        if show && self.text_ui {
            slideshow::render_slideshow_text(
                frame,
                &view,
                view.scene.context("No slide selected")?,
            );
        } else if show {
            slideshow::render_slideshow_halfblock(
                frame,
                &view,
                view.scene.context("No slide selected")?,
                &mut self.media,
                &mut self.fonts.fonts,
                &mut self.fonts.swash,
            );
        } else {
            let edit =
                text_ui::draw_text_ui_scrolled(frame, &view, &mut self.hits, self.ui.help_scroll);
            // Above the base view only. A modal or popover keeps its own hits on top.
            if self.ui.active_popover.is_none()
                && matches!(
                    self.ui.edit_mode,
                    EditMode::Normal | EditMode::InlineText { .. }
                )
            {
                push_divider_hits(&self.layout, &mut self.hits);
                let styles = &view.styles;
                let mut g = dialogs::Cells {
                    buf: frame.buffer_mut(),
                    styles,
                };
                if let Some(pos) = paint_find_bar(&mut g, &view, &mut self.hits) {
                    frame.set_cursor_position(pos);
                }
            }
            // Clicks, drags and vertical moves follow the rows this frame showed.
            if let Some((top, width)) = edit {
                self.editor.set_scroll(top);
                self.editor.set_width(width);
            }
        }
        if self.no_color {
            // Slide content can supply its own RGB fills independently of the theme.
            for cell in &mut frame.buffer_mut().content {
                cell.fg = ratatui::style::Color::Reset;
                cell.bg = ratatui::style::Color::Reset;
            }
        }
        self.finish_paint();
        Ok(())
    }
}

fn paint_drawer(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
    area: Rect,
) {
    match view.right_drawer.map(|d| d.kind) {
        Some(DrawerKind::Format) => format_drawer::paint_pixel(view, ctx, hits),
        Some(DrawerKind::Selection) => selection_pane::paint_drawer(view, ctx, hits),
        Some(DrawerKind::Transitions) => theme_prefs::paint_transitions_drawer(view, ctx, hits),
        Some(DrawerKind::Animations) => theme_prefs::paint_animations_drawer(view, ctx, hits),
        _ => review_drawer::paint(view, ctx, hits, area),
    }
}

/// The text UI renderer of a drawer added in Milestone 2, if `kind` is one.
type TextDrawer = fn(&mut ratatui::Frame<'_>, Rect, &StudioFrameView<'_>, &mut HitMap<StudioHit>);
pub(super) fn text_drawer(kind: DrawerKind) -> Option<TextDrawer> {
    match kind {
        DrawerKind::Selection => Some(selection_pane::render_text),
        DrawerKind::Transitions | DrawerKind::Animations => Some(theme_prefs::render_text_drawer),
        _ => None,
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
        app.no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
        if app.no_color || protocol == ProtocolArg::Halfblock {
            app.text_ui = true;
            app.protocol = TerminalImageProtocol::Halfblock;
            app.f6_locked = true;
            return;
        }
        if app.text_ui {
            app.f6_locked = false;
            // The first F6 will probe the requested graphics protocol.
            app.protocol = match protocol {
                ProtocolArg::Sixel => TerminalImageProtocol::Sixel,
                ProtocolArg::Iterm2 => TerminalImageProtocol::ITerm2,
                _ => TerminalImageProtocol::Kitty,
            };
            return;
        }
        let (caps, passthrough) =
            probe_terminal_graphics_caps_with_passthrough(protocol.to_preference());
        self.caps = caps;
        self.compositor.set_tmux_passthrough(passthrough);
        app.f6_locked = caps.protocol == TerminalImageProtocol::Halfblock;
        app.text_ui = app.f6_locked;
        app.protocol = caps.protocol;
        if app.text_ui {
            app.toasts.warn("No graphics reply. Using text view.");
        } else {
            app.ensure_system_fonts();
            app.check_korean_font();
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
        let slots = match damage {
            InputOutcome::Base if app.dirty_slots.is_empty() => DirtySlots::ALL,
            InputOutcome::Base | InputOutcome::Ignored => app.dirty_slots,
            InputOutcome::NotesOnly => DirtySlots::NOTES,
            InputOutcome::Overlay => DirtySlots::OVERLAY,
        };
        if area.is_empty() || slots.is_empty() {
            app.dirty_slots = DirtySlots::NONE;
            return Ok(());
        }
        let proto = self.caps.protocol;
        if !app.text_ui && proto != TerminalImageProtocol::Halfblock {
            let cell = self.caps.cell_px;
            let fonts = app.require_fonts();
            let painted = fonts.is_ok().then(|| {
                app.paint_internal(
                    &mut self.compositor,
                    proto,
                    cell,
                    area,
                    slots,
                    Some(3),
                    false,
                )
            });
            if let Some(cursor) = painted.flatten() {
                self.compositor.emit(out, proto, &mut self.tracker, &[])?;
                if let Some((x, y)) = cursor {
                    write!(out, "\x1b[{};{}H\x1b[?25h", y + 1, x + 1)?;
                } else {
                    out.write_all(b"\x1b[?25l")?;
                }
                return Ok(());
            }
            self.clear(out)?;
            match fonts {
                Ok(()) => app
                    .toasts
                    .warn("Graphics unavailable at this size. Using text view."),
                Err(e) => app.toasts.error(e.to_string()),
            }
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
        } else {
            app.dirty_slots = DirtySlots::NONE;
        }
        Ok(())
    }
}

/// Draw one synchronized frame. Returns the damage left over and the next HUD tick.
fn draw_frame(
    app: &mut StudioApp,
    display: &mut Display,
    out: &mut impl Write,
    area: Rect,
    damage: InputOutcome,
    pacer: &mut FramePacer,
) -> Result<(InputOutcome, Option<Instant>)> {
    let sync = SyncGuard::begin()?;
    display.draw(app, area, damage, out)?;
    out.flush()?;
    sync.finish()?;
    pacer.mark_rendered(Instant::now());
    app.frame_drawn();
    let damage = if app.dirty_slots.is_empty() {
        InputOutcome::Ignored
    } else {
        InputOutcome::Base
    };
    let hud_due = app
        .ui
        .slideshow
        .as_ref()
        .filter(|s| s.presenter_hud)
        .map(|s| s.started_at + Duration::from_secs(s.started_at.elapsed().as_secs() + 1));
    Ok((damage, hud_due))
}

/// What decides hit geometry besides the layout, compared around each event.
fn hit_shape(app: &StudioApp) -> impl PartialEq {
    (
        app.text_ui,
        app.ui.active_popover,
        std::mem::discriminant(&app.ui.edit_mode),
        app.right_drawer.as_ref().map(|d| (d.kind, d.width)),
        app.ui.find.rows(),
        app.ui.slideshow.is_some(),
        app.ui.compact_filmstrip_open,
        app.ui.active_tab,
        app.ui.view_mode,
    )
}

/// When the loop must wake without input; None sleeps until the next event.
pub(super) fn next_ui_deadline(
    now: Instant,
    app: &StudioApp,
    frame: Option<Instant>,
    resize_probe_due: Option<Instant>,
) -> Option<Instant> {
    let ms = Duration::from_millis;
    // A Files drawer index running in the background is polled often.
    let indexing = app.ui.files_indexing.then(|| now + ms(100));
    let auditing = audit_drawer::is_pending(app).then(|| now + ms(50));
    let show = app.ui.slideshow.as_ref();
    let transition = show
        .filter(|s| {
            let dur = ms(s.transition_dur_ms.into());
            s.transition_started
                .is_some_and(|t| now.saturating_duration_since(t) < dur)
        })
        .map(|_| now + ms(16));
    let advance = show
        .filter(|s| !(s.blackout || s.whiteout || s.grid_open || s.help_open || s.timer_paused))
        .and_then(|s| Some(s.slide_entered_at + ms(s.advance_ms?.into())));
    // The presenter clock turns over on whole seconds of shown time.
    let clock = show
        .filter(|s| s.presenter_hud && !s.timer_paused)
        .map(|s| {
            let since = s.timer_resumed_at.unwrap_or(s.started_at);
            let elapsed =
                s.timer_accum_ms + now.saturating_duration_since(since).as_millis() as u64;
            now + ms(1000 - elapsed % 1000)
        });
    [
        frame,
        resize_probe_due,
        app.toasts.next_expiry(),
        indexing,
        auditing,
        transition,
        show.and_then(|s| s.anim_due),
        advance,
        clock,
    ]
    .into_iter()
    .flatten()
    .min()
}

pub fn run_studio(path: Option<&Path>, flags: UiFlags) -> Result<()> {
    run_scoped(path, flags, PathScope::default(), false)
}

/// Queue one event. Requests from outside wait for the input that arrived before them.
fn queue_event(app: &mut StudioApp, backlog: &mut TermEventBacklog, ev: StudioEvent) -> Result<()> {
    match ev {
        StudioEvent::Terminal(ev) => backlog.push_interactive(ev, app.is_drag_active()),
        StudioEvent::InputClosed => return Err(RecvError.into()),
        ev => app.receive(ev),
    }
    Ok(())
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
    // A text view scans the OS fonts only once it shapes a slide.
    let mut app = StudioApp::new_with_fonts(session, flags.ko, flags.text_ui, StudioFonts::empty());
    app.scope = scope;
    app.read_only = read_only;
    app.persist_prefs = true;
    // Saved preferences stay out of `new`, so headless sessions ignore them.
    theme_prefs::apply_to_app(&mut app, &theme_prefs::load());
    app.ui.ko |= flags.ko;
    let mut guard = TerminalGuard::enter_with_options(TerminalOptions {
        mouse: false,
        focus_change: true,
        keyboard_enhancement: true,
        ..Default::default()
    })?;
    let mut display = Display::default();
    display.probe(&mut app, flags.protocol);
    if !app.text_ui {
        app.require_fonts()?;
    }
    let mut mouse_on = app.ui.mouse_capture;
    guard.set_mouse_capture(mouse_on)?;
    let (sender, reader) = mpsc::channel();
    let input = live::InputSender(sender.clone());
    let events = EventReader::spawn(move |ev| input.send(ev))?;
    app.go_live(sender, !flags.no_bridge);
    let mut out = io::BufWriter::with_capacity(256 * 1024, io::stdout());
    struct AuditGuard;
    impl Drop for AuditGuard {
        fn drop(&mut self) {
            audit_drawer::set_async_mode(false);
            audit_drawer::shutdown();
            slideshow::clear_frames();
        }
    }
    audit_drawer::set_async_mode(true);
    let _audit_guard = AuditGuard;
    let result = (|| -> Result<()> {
        let (w, h) = terminal::size()?;
        let mut area = Rect::new(0, 0, w, h);
        let mut pacer = FramePacer::default();
        let mut damage = InputOutcome::Base;
        let mut hud_due = None;
        let mut backlog = TermEventBacklog::new();
        // A resize refreshes the cell size once the terminal settles.
        let mut resize_probe_due: Option<Instant> = None;
        // Later pointer events must hit the geometry an earlier event changed.
        let mut force_draw_for_hits = false;
        while !app.quit {
            let now = Instant::now();
            if app.ui.mouse_capture != mouse_on {
                mouse_on = app.ui.mouse_capture;
                guard.set_mouse_capture(mouse_on)?;
            }
            if app.ui.slideshow.is_some() {
                match slideshow::tick(&mut app, now) {
                    slideshow::SlideshowOutcome::RedrawOverlay => {
                        app.dirty_slots |= DirtySlots::OVERLAY;
                        damage = damage.max(InputOutcome::Overlay);
                    }
                    slideshow::SlideshowOutcome::RedrawBase
                    | slideshow::SlideshowOutcome::Exited => {
                        app.mark_dirty(DirtySlots::ALL);
                        damage = InputOutcome::Base;
                    }
                    _ => {}
                }
            }
            let live = app.ui.slideshow.is_none();
            if app.toasts.tick(now) && live {
                app.mark_dirty(DirtySlots::STATUS);
                damage = InputOutcome::Base;
            }
            if backlog.is_empty() {
                while let Ok(ev) = reader.try_recv() {
                    queue_event(&mut app, &mut backlog, ev)?;
                }
            }
            if backlog.is_empty() && app.settle() && live {
                damage = InputOutcome::Base;
            }
            // Input must not move the view between a goto and its frame.
            force_draw_for_hits |= app.awaits_frame();
            if review_drawer::poll_index_result(&mut app) && live {
                app.mark_dirty(DirtySlots::RIGHT_DRAWER | DirtySlots::STATUS);
                damage = InputOutcome::Base;
            }
            if app
                .right_drawer
                .as_ref()
                .is_some_and(|d| d.kind == DrawerKind::Audit)
            {
                audit_drawer::request_async(&mut app);
            }
            if audit_drawer::poll_result(&app) && live {
                app.mark_dirty(DirtySlots::RIGHT_DRAWER | DirtySlots::STATUS);
                damage = InputOutcome::Base;
            }
            if hud_due.is_some_and(|due| now >= due) {
                app.dirty_slots |= DirtySlots::OVERLAY;
                damage = damage.max(InputOutcome::Overlay);
                hud_due = None;
            }
            if resize_probe_due.take_if(|due| now >= *due).is_some() && !app.text_ui {
                let before = display.caps.cell_px;
                refresh_cell_px_paused(Some(&events), &guard, || {
                    refresh_cell_pixel_size_with_passthrough(
                        &mut display.caps,
                        display.compositor.tmux_passthrough(),
                    )
                });
                if display.caps.cell_px != before {
                    display.clear(&mut out)?;
                    app.mark_dirty(DirtySlots::ALL);
                    damage = InputOutcome::Base;
                }
            }
            let needs_draw = damage != InputOutcome::Ignored || !app.dirty_slots.is_empty();
            if needs_draw && (force_draw_for_hits || pacer.next_render_deadline(now).is_none()) {
                (damage, hud_due) =
                    draw_frame(&mut app, &mut display, &mut out, area, damage, &mut pacer)?;
                force_draw_for_hits = false;
            }
            if backlog.is_empty() && !app.has_queued_goto() {
                let now = Instant::now();
                let frame = if damage != InputOutcome::Ignored || !app.dirty_slots.is_empty() {
                    pacer.next_render_deadline(now)
                } else {
                    None
                };
                let deadline = next_ui_deadline(now, &app, frame, resize_probe_due)
                    .into_iter()
                    .chain(hud_due)
                    .min();
                let ev = match deadline {
                    None => reader.recv()?,
                    Some(at) => {
                        match reader.recv_timeout(at.saturating_duration_since(Instant::now())) {
                            Ok(ev) => ev,
                            Err(RecvTimeoutError::Timeout) => continue,
                            Err(e) => return Err(e.into()),
                        }
                    }
                };
                queue_event(&mut app, &mut backlog, ev)?;
            }
            let started = Instant::now();
            for _ in 0..BATCH_EVENT_CAP {
                let Ok(ev) = reader.try_recv() else { break };
                queue_event(&mut app, &mut backlog, ev)?;
                if started.elapsed() >= BATCH_TIME_CAP {
                    break;
                }
            }
            let batch = backlog.drain_batch_interactive(
                BATCH_EVENT_CAP,
                BATCH_TIME_CAP,
                app.is_drag_active(),
            );
            for (i, ev) in batch.iter().enumerate() {
                if let Event::Resize(w, h) = *ev {
                    area = Rect::new(0, 0, w, h);
                    display.clear(&mut out)?;
                    resize_probe_due =
                        (!app.text_ui).then(|| Instant::now() + Duration::from_millis(100));
                }
                let was_text = app.text_ui;
                let shape = hit_shape(&app);
                app.dirty_slots_recorded = false;
                let outcome = input::handle_event(&mut app, ev.clone(), area);
                if outcome != InputOutcome::Ignored {
                    damage = damage.max(outcome);
                    if !app.dirty_slots_recorded {
                        match outcome {
                            InputOutcome::Base => app.mark_dirty(DirtySlots::ALL),
                            InputOutcome::NotesOnly => {
                                app.mark_dirty_preserve_hits(DirtySlots::NOTES)
                            }
                            InputOutcome::Overlay => app.dirty_slots |= DirtySlots::OVERLAY,
                            InputOutcome::Ignored => {}
                        }
                    }
                }
                if was_text != app.text_ui {
                    display.clear(&mut out)?;
                    resize_probe_due = None;
                    if !app.text_ui {
                        refresh_cell_px_paused(Some(&events), &guard, || {
                            display.probe(&mut app, flags.protocol)
                        });
                    }
                    app.mark_dirty(DirtySlots::ALL);
                    damage = InputOutcome::Base;
                }
                let hits_changed = event_invalidates_hitmap(ev)
                    || matches!(ev, Event::Mouse(m) if matches!(m.kind, MouseEventKind::Up(_)))
                    || shape != hit_shape(&app);
                if hits_changed {
                    force_draw_for_hits = true;
                    let more_mouse = batch[i + 1..].iter().any(|e| matches!(e, Event::Mouse(_)));
                    let needs_draw = damage != InputOutcome::Ignored || !app.dirty_slots.is_empty();
                    if !app.quit && more_mouse && needs_draw {
                        (damage, hud_due) =
                            draw_frame(&mut app, &mut display, &mut out, area, damage, &mut pacer)?;
                        force_draw_for_hits = false;
                    }
                }
                if app.quit {
                    break;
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

impl StudioApp {
    /// Shift+Space: the Hangul IME only, never the UI language.
    pub fn toggle_ime(&mut self) {
        self.editor.flush();
        self.ui.ime_hangul = !self.ui.ime_hangul;
        self.editor.hangul = self.ui.ime_hangul;
    }

    /// Load the file again and keep the slide, zoom and panels. A failed open changes nothing.
    fn reload_deck(&mut self) -> Result<()> {
        let (index, slide_id) = (self.current_slide_index(), self.ui.selected_slide_id);
        let (view, part) = (self.ui.view_mode, self.ui.master_part.clone());
        let ids = canvas_edit::selection(self);
        let notes_scroll = self.ui.notes_scroll;
        self.session.reload()?;
        self.reset_session_caches();
        self.deck_changed(Some(0));
        let deck = self.session.deck();
        let kept = deck.slides().iter().position(|s| s.slide_id == slide_id);
        let last = deck.slides().len().saturating_sub(1);
        let has_part = filmstrip::master_parts(deck)
            .iter()
            .any(|p| Some(&p.part) == part.as_ref());
        self.select_slide_by_index(kept.unwrap_or(index.min(last)));
        if view != ViewMode::SlideMaster || has_part {
            self.ui.view_mode = view;
            self.ui.master_part = part;
        }
        if kept.is_some() {
            self.ui.notes_scroll = notes_scroll;
            if view != ViewMode::SlideMaster {
                let shapes = self.session.deck().shapes(slide_id).unwrap_or_default();
                canvas_edit::select(
                    self,
                    shapes.iter().map(|s| s.id).filter(|id| ids.contains(id)),
                );
            }
        }
        if self.ui.find.open {
            self.find_refresh();
        }
        self.watch_source(false);
        self.toasts.success(if self.ui.ko {
            "다시 불러왔습니다"
        } else {
            "Reloaded from disk"
        });
        Ok(())
    }

    /// Derive the contextual ribbon tabs from the selection. A contextual tab
    /// that no longer applies falls back to Home.
    pub fn sync_focus_context(&mut self) {
        let slide_id = self.ui.selected_slide_id;
        let key = self.active_slide_key(slide_id);
        let context = self.ui.selected_shape_id.and_then(|id| {
            match self.active_slide.as_ref().filter(|c| c.key == key) {
                Some(c) => shape_focus(&c.shapes, id),
                None => shape_focus(&self.session.deck().shapes(slide_id).ok()?, id),
            }
        });
        let context = match self.ui.view_mode {
            ViewMode::SlideMaster => FocusContext::SlideMaster,
            _ => context.unwrap_or(FocusContext::None),
        };
        self.ui.focus_context = context;
        if self.ui.active_tab.is_contextual() && !context.tabs().contains(&self.ui.active_tab) {
            self.ui.active_tab = RibbonTabId::Home;
        }
    }

    fn active_slide_key(&self, slide_id: u32) -> (u64, u64, u64, u32) {
        let revision = self.session.deck().package().revision();
        (self.session_id, self.deck_epoch, revision, slide_id)
    }

    /// Parse the active slide's shapes, notes and comments once per revision.
    pub(super) fn prepare_active_slide(&mut self) {
        let Some(slide_id) = self.current_slide_id() else {
            self.active_slide = None;
            return;
        };
        let key = self.active_slide_key(slide_id);
        let ids: Vec<u32> = canvas_edit::selection(self).into_iter().collect();
        if let Some(c) = self.active_slide.as_mut().filter(|c| c.key == key) {
            if c.sel_key != ids {
                c.text_states = text_states_for(&c.shapes, &ids);
                c.sel_key = ids;
            }
            return;
        }
        let deck = self.session.deck();
        let shapes = deck.shapes(slide_id).unwrap_or_default();
        let notes = deck
            .notes(slide_id)
            .ok()
            .flatten()
            .map_or_else(String::new, |n| plain(&n.body));
        let comments = deck.comments(slide_id).unwrap_or_default();
        let animations = deck.slide_animations(slide_id).unwrap_or_default();
        let hidden_shapes = deck
            .slides()
            .iter()
            .find(|s| s.slide_id == slide_id)
            .map(|s| crate::render::hidden_shape_ids(deck, &s.part_path))
            .unwrap_or_default();
        self.active_slide = Some(ActiveSlideCache {
            key,
            text_states: text_states_for(&shapes, &ids),
            shapes,
            notes,
            comments,
            sel_key: ids,
            animations,
            hidden_shapes,
        });
    }

    /// A pointer drag is under way, so moves must not be coalesced away.
    pub(super) fn is_drag_active(&self) -> bool {
        self.zoom_drag
            || self.ui.filmstrip_drag.is_some()
            || self.ui.drawer_drag.is_some()
            || self.ui.notes_drag.is_some()
            || self.manip.drag.is_some()
            || self.ui.drag_reorder.as_ref().is_some_and(|d| d.is_active())
    }

    pub(super) fn open_dialog(&mut self, state: DialogState) {
        self.leave_drawer();
        self.ui.active_popover = None;
        self.editor = Editor::new(self.ui.ime_hangul);
        self.editor.caret = state.focused_len();
        self.ui.edit_mode = EditMode::Dialog(Box::new(state));
    }

    /// Close or submit the open dialog. A failed submit reopens the form with the error.
    pub(super) fn finish_dialog(&mut self, outcome: DialogOutcome) {
        match outcome {
            DialogOutcome::Cancel => {
                self.pending_save = None;
                self.pending_edits = None;
                self.cancel_inline_edit();
            }
            DialogOutcome::Submit { secondary } => {
                let EditMode::Dialog(state) =
                    std::mem::replace(&mut self.ui.edit_mode, EditMode::Normal)
                else {
                    return;
                };
                let mut retry = state.clone();
                if let Err(e) = self.submit_dialog(*state, secondary) {
                    let msg = sanitize_terminal_inline(&e.to_string()).into_owned();
                    if matches!(self.ui.edit_mode, EditMode::Normal) {
                        retry.error = Some(msg);
                        self.ui.edit_mode = EditMode::Dialog(retry);
                    } else {
                        self.toasts.error(msg);
                    }
                }
            }
            DialogOutcome::Ignored | DialogOutcome::Redraw => {}
        }
    }

    fn submit_dialog(&mut self, state: DialogState, secondary: bool) -> Result<()> {
        use DialogKind::*;
        let label = state.title.clone();
        let label = Some(label.as_str());
        let slide_id = self.current_slide_id().context("No slide selected");
        let text = |id: &str| Some(state.text(id).trim().to_owned()).filter(|s| !s.is_empty());
        match state.kind {
            SignatureMacroConsent if state.payload_tag == "unprotect" => {
                let (edits, label) = self.pending_edits.take().context("Nothing to apply")?;
                let opts = EditOptions {
                    force_unprotect: true,
                    ..Default::default()
                };
                let changed = self
                    .session
                    .apply_edits_labeled(&edits, &opts, label.as_deref())?;
                self.edited(changed, None);
            }
            SaveOverwriteConsent | SignatureMacroConsent => {
                let (path, mut opts) = self
                    .pending_save
                    .take()
                    .unwrap_or((state.target_path.clone(), SaveOptions::default()));
                match state.payload_tag.as_str() {
                    "overwrite" => opts.allow_overwrite_target.clone_from(&path),
                    "macros" => opts.allow_macro_loss = true,
                    // A signed original stays intact: save a copy elsewhere.
                    _ => {
                        self.begin_input(EditMode::SaveAs, String::new());
                        return Ok(());
                    }
                }
                self.save_to(path, opts)?;
            }
            ShapeGeometry => {
                let slide_id = slide_id?;
                let shape_id = state.target_id.context("Select a shape")?;
                let shape = selected_shape(self.session.deck().shapes(slide_id)?, shape_id)
                    .context("Missing shape")?;
                let mut xfrm = canvas_edit::transform(&shape).context("Missing shape bounds")?;
                let emu = |id: &str, old: i64| {
                    state
                        .number(id)
                        .map_or(old, |pt| (pt * 12700.).round() as i64)
                };
                xfrm.off_x = emu("x", xfrm.off_x);
                xfrm.off_y = emu("y", xfrm.off_y);
                xfrm.ext_cx = emu("w", xfrm.ext_cx).max(1);
                xfrm.ext_cy = emu("h", xfrm.ext_cy).max(1);
                if let Some(deg) = state.number("rot") {
                    xfrm.rot_60k = (deg.rem_euclid(360.) * 60_000.).round() as i32 % 21_600_000;
                }
                let edit = PptxEdit::MoveResizeRotateShape {
                    slide_id,
                    shape_id,
                    xfrm,
                };
                canvas_edit::apply(self, &[edit], [shape_id].into())?;
            }
            SlideSize => {
                let inch = |id: &str| state.number(id).map(|v| (v * 914_400.).round() as i64);
                let size = match state.selected("preset") {
                    0 => bitefoundry_pptx::SlideSize {
                        cx_emu: 12_192_000,
                        cy_emu: 6_858_000,
                        kind: None,
                    },
                    1 => bitefoundry_pptx::SlideSize {
                        cx_emu: 9_144_000,
                        cy_emu: 6_858_000,
                        kind: Some("screen4x3".into()),
                    },
                    _ => bitefoundry_pptx::SlideSize {
                        cx_emu: inch("w").context("Width")?,
                        cy_emu: inch("h").context("Height")?,
                        kind: None,
                    },
                };
                self.apply_labeled_edits(&[PptxEdit::SetSlideSize(size)], label, None)?;
            }
            HeaderFooter => {
                let spec = HeaderFooterSpec {
                    sld_num: state.checked("number"),
                    dt: state.checked("date"),
                    ftr: state.checked("footer"),
                    dt_text: text("date_text"),
                    ftr_text: text("footer_text"),
                    ..Default::default()
                };
                let slide_id = if secondary { None } else { Some(slide_id?) };
                self.apply_labeled_edits(
                    &[PptxEdit::SetHeaderFooter { slide_id, spec }],
                    label,
                    None,
                )?;
            }
            DocProperties => {
                let old = self.session.deck().core_properties()?.unwrap_or_default();
                // Only changed fields, so an untouched empty field stays absent.
                let pick = |id: &str, old: &Option<String>| {
                    let value = state.text(id).trim();
                    (value != old.as_deref().unwrap_or_default()).then(|| value.to_owned())
                };
                let props = CoreProperties {
                    title: pick("title", &old.title),
                    subject: pick("subject", &old.subject),
                    creator: pick("creator", &old.creator),
                    keywords: pick("keywords", &old.keywords),
                    category: pick("category", &old.category),
                    description: pick("description", &old.description),
                    ..Default::default()
                };
                if props != CoreProperties::default() {
                    self.apply_labeled_edits(&[PptxEdit::SetCoreProperties(props)], label, None)?;
                }
            }
            Sanitize => {
                let edit = PptxEdit::Sanitize {
                    doc_props: state.checked("doc_props"),
                    thumbnail: state.checked("thumbnail"),
                    comments: state.checked("comments"),
                    notes: state.checked("notes"),
                    hidden_slides: state.checked("hidden_slides"),
                };
                self.apply_labeled_edits(&[edit], label, None)?;
            }
            SectionAdd | SectionRename | ShapeRename | MasterRename => {
                selection_pane::submit_dialog(self, &state)?
            }
            MergeDeck | DiffDeck | SplitDeck | Preferences | ThemeVariant | AnimationEdit
            | CustomShows => theme_prefs::submit_dialog(self, &state)?,
            _ => popovers::apply_dialog(self, state, secondary)?,
        }
        Ok(())
    }

    fn build_dialog(&self, action: ActionId) -> Result<DialogState> {
        use ActionId::*;
        let ko = self.ui.ko;
        let t = |en: &'static str, kr: &'static str| if ko { kr } else { en };
        let title = action.label(ko);
        let deck = self.session.deck();
        let field = DialogField::checkbox;
        let mut d = match action {
            DocProperties => {
                let p = deck.core_properties()?.unwrap_or_default();
                let v = |s: &Option<String>| s.clone().unwrap_or_default();
                DialogState::new(
                    DialogKind::DocProperties,
                    ko,
                    title,
                    vec![
                        DialogField::text("title", t("Title", "제목"), v(&p.title)),
                        DialogField::text("subject", t("Subject", "주제"), v(&p.subject)),
                        DialogField::text("creator", t("Author", "작성자"), v(&p.creator)),
                        DialogField::text("keywords", t("Keywords", "키워드"), v(&p.keywords)),
                        DialogField::text("category", t("Category", "범주"), v(&p.category)),
                        DialogField::multiline(
                            "description",
                            t("Comments", "설명"),
                            v(&p.description),
                        ),
                    ],
                )
            }
            SanitizeDeck => {
                let mut d = DialogState::new(
                    DialogKind::Sanitize,
                    ko,
                    title,
                    vec![
                        field("doc_props", t("Document properties", "문서 속성"), true),
                        field("thumbnail", t("Thumbnail", "미리 보기 그림"), true),
                        field("comments", t("Comments", "댓글"), true),
                        field("notes", t("Speaker notes", "발표자 노트"), false),
                        field("hidden_slides", t("Hidden slides", "숨긴 슬라이드"), false),
                    ],
                );
                d.confirm_label = t("Remove", "제거").into();
                d
            }
            SlideSize => {
                let size = &deck.summary().slide_size;
                let inch = |emu: i64| emu as f64 / 914_400.;
                let preset = match (size.cx_emu, size.cy_emu) {
                    (12_192_000, 6_858_000) => 0,
                    (9_144_000, 6_858_000) => 1,
                    _ => 2,
                };
                let range = (Some(1.), Some(56.));
                DialogState::new(
                    DialogKind::SlideSize,
                    ko,
                    title,
                    vec![
                        DialogField::choice(
                            "preset",
                            t("Size", "크기"),
                            &[
                                t("Widescreen 16:9", "와이드스크린 16:9"),
                                t("Standard 4:3", "표준 4:3"),
                                t("Custom", "사용자 지정"),
                            ],
                            preset,
                        ),
                        DialogField::number(
                            "w",
                            t("Width", "너비"),
                            inch(size.cx_emu),
                            range,
                            0.1,
                            "in",
                        ),
                        DialogField::number(
                            "h",
                            t("Height", "높이"),
                            inch(size.cy_emu),
                            range,
                            0.1,
                            "in",
                        ),
                    ],
                )
            }
            HeaderFooter => {
                let mut d = DialogState::new(
                    DialogKind::HeaderFooter,
                    ko,
                    title,
                    vec![
                        field("number", t("Slide number", "슬라이드 번호"), true),
                        field("date", t("Date", "날짜"), false),
                        DialogField::text("date_text", t("Date text", "날짜 텍스트"), ""),
                        field("footer", t("Footer", "바닥글"), false),
                        DialogField::text("footer_text", t("Footer text", "바닥글 텍스트"), ""),
                    ],
                );
                d.confirm_label = t("Apply", "적용").into();
                d.secondary_label = Some(t("Apply to all", "모두 적용").into());
                d
            }
            EditSizePos => {
                let shape_id = self
                    .ui
                    .selected_shape_id
                    .context(t("Select a shape", "도형을 선택하세요"))?;
                let shape = selected_shape(deck.shapes(self.ui.selected_slide_id)?, shape_id)
                    .context("Missing shape")?;
                let x = canvas_edit::transform(&shape).context("Missing shape bounds")?;
                let pt = |emu: i64| emu as f64 / 12700.;
                let any = (None, None);
                let size = (Some(0.01), None);
                let mut d = DialogState::new(
                    DialogKind::ShapeGeometry,
                    ko,
                    title,
                    vec![
                        DialogField::number("x", "X", pt(x.off_x), any, 1., "pt"),
                        DialogField::number("y", "Y", pt(x.off_y), any, 1., "pt"),
                        DialogField::number("w", t("Width", "너비"), pt(x.ext_cx), size, 1., "pt"),
                        DialogField::number("h", t("Height", "높이"), pt(x.ext_cy), size, 1., "pt"),
                        DialogField::number(
                            "rot",
                            t("Rotation", "회전"),
                            f64::from(x.rot_60k) / 60_000.,
                            (Some(0.), Some(360.)),
                            15.,
                            "°",
                        ),
                    ],
                );
                d.target_id = Some(shape_id);
                d
            }
            _ => anyhow::bail!("No dialog for {action:?}"),
        };
        d.ko = ko;
        Ok(d)
    }

    /// Folder for file pickers and indexing: the last used one, else the deck's.
    fn browse_dir(&self) -> PathBuf {
        self.ui
            .files_dir
            .clone()
            .or_else(|| {
                self.session
                    .path()
                    .and_then(Path::parent)
                    .map(Path::to_path_buf)
            })
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default()
    }

    /// Save in place (`None`) or to `path`. An overwrite, macro loss or signed
    /// original stops at a question instead of failing.
    fn save_to(&mut self, path: Option<PathBuf>, opts: SaveOptions) -> Result<()> {
        anyhow::ensure!(!self.read_only, "writes disabled by --read-only");
        let result = match &path {
            Some(p) => self.session.save_as(p, opts.clone()),
            None => self.session.save(opts.clone()),
        };
        let ko = self.ui.ko;
        let t = |en: &'static str, kr: &'static str| if ko { kr } else { en };
        let (kind, tag, [title, message, confirm]) = match result {
            Ok(()) => {
                self.saved();
                return Ok(());
            }
            Err(OpsError::Conflict(m)) if m == "output already exists" && path.is_some() => (
                DialogKind::SaveOverwriteConsent,
                "overwrite",
                [
                    t("Replace file?", "파일 바꾸기"),
                    t(
                        "{name} already exists. Replace it?",
                        "{name} 파일이 이미 있습니다. 바꿀까요?",
                    ),
                    t("Replace", "바꾸기"),
                ],
            ),
            Err(OpsError::Forbidden(m)) if m == PptxError::MacroLossRequiresConsent.to_string() => {
                (
                    DialogKind::SignatureMacroConsent,
                    "macros",
                    [
                        t("Macros will be removed", "매크로 제거"),
                        t(
                            "A .pptx file cannot keep this deck's macros. Save without them?",
                            "pptx 파일에는 매크로를 저장할 수 없습니다. 매크로 없이 저장할까요?",
                        ),
                        t("Save without macros", "매크로 없이 저장"),
                    ],
                )
            }
            Err(OpsError::Forbidden(m)) if m == PptxError::SignedOriginalOverwrite.to_string() => (
                DialogKind::SignatureMacroConsent,
                "signed",
                [
                    t("Digitally signed", "디지털 서명됨"),
                    t(
                        "Saving over the signed original would break its signature. Save a copy?",
                        "서명된 원본에 저장하면 서명이 깨집니다. 사본으로 저장할까요?",
                    ),
                    t("Save a copy", "사본으로 저장"),
                ],
            ),
            Err(e) => return Err(e.into()),
        };
        let name = path
            .as_deref()
            .or(self.session.path())
            .and_then(Path::file_name)
            .map(|n| sanitize_terminal_inline(&n.to_string_lossy()).into_owned())
            .unwrap_or_default();
        let message = message.replace("{name}", &name);
        let mut dialog = DialogState::confirm(kind, ko, title, message, confirm);
        dialog.payload_tag = tag.into();
        dialog.target_path.clone_from(&path);
        self.pending_save = Some((path, opts));
        self.open_dialog(dialog);
        Ok(())
    }

    /// Index the Files drawer's folder for search. Under --read-only the index is never opened.
    pub(super) fn index_files(&mut self) {
        let ko = self.ui.ko;
        if self.read_only {
            self.toasts.info(if ko {
                "읽기 전용 모드에서는 색인하지 않습니다"
            } else {
                "Read-only: indexing is off"
            });
            return;
        }
        let root = self.browse_dir();
        let result = crate::index::open_index_rw(&crate::index::default_db_path())
            .and_then(|mut db| crate::index::index_root(&mut db, &root));
        match result {
            Ok(stats) => {
                self.toasts.success(if ko {
                    format!("색인: 추가 {} · 갱신 {}", stats.added, stats.updated)
                } else {
                    format!("Indexed: {} added · {} updated", stats.added, stats.updated)
                });
                review_drawer::populate_files(self);
            }
            Err(e) => self.toasts.error(e.to_string()),
        }
    }

    /// Recompute the find matches in shape text and notes. ASCII case folding
    /// keeps byte offsets valid for the source text.
    pub(super) fn find_refresh(&mut self) {
        if self.ui.find.query.is_empty() {
            self.ui.find.matches.clear();
            self.ui.find.current = 0;
            return;
        }
        let deck = self.session.deck();
        let key = (self.session_id, self.deck_epoch, deck.package().revision());
        if self.find_corpus.as_ref().is_none_or(|c| c.key != key) {
            let mut entries = vec![];
            for slide in deck.slides() {
                let shapes = deck.shapes(slide.slide_id).unwrap_or_default();
                let texts = shapes.into_iter().filter_map(|s| match s.kind {
                    ShapeKind::Shape { text: Some(t), .. } => {
                        Some((Some(s.id), "shape", plain(&t)))
                    }
                    _ => None,
                });
                let notes = deck.notes(slide.slide_id).ok().flatten();
                let notes = notes.map(|n| (None, "notes", plain(&n.body)));
                for (shape_id, kind, text) in texts.chain(notes) {
                    let lower = text.to_ascii_lowercase();
                    entries.push((slide.slide_id, slide.index, shape_id, kind, text, lower));
                }
            }
            self.find_corpus = Some(FindCorpus { key, entries });
        }
        let find = &self.ui.find;
        let needle = if find.case_sensitive {
            find.query.clone()
        } else {
            find.query.to_ascii_lowercase()
        };
        let mut matches = vec![];
        let entries = self.find_corpus.as_ref().map_or(&[][..], |c| &c.entries);
        for (slide_id, slide_index, shape_id, kind, text, lower) in entries {
            let hay = if find.case_sensitive { text } else { lower };
            for (start, _) in hay.match_indices(&needle) {
                let end = start + needle.len();
                let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
                if find.whole_word
                    && (word(text[..start].chars().next_back()) || word(text[end..].chars().next()))
                {
                    continue;
                }
                let from = text[..start]
                    .char_indices()
                    .rev()
                    .nth(19)
                    .map_or(0, |(i, _)| i);
                let to = text[end..]
                    .char_indices()
                    .nth(20)
                    .map_or(text.len(), |(i, _)| end + i);
                matches.push(FindMatch {
                    slide_id: *slide_id,
                    slide_index: *slide_index,
                    shape_id: *shape_id,
                    source_kind: (*kind).into(),
                    start_byte: start,
                    end_byte: end,
                    snippet: text[from..to].replace('\n', " "),
                });
            }
        }
        let find = &mut self.ui.find;
        find.current = find.current.min(matches.len().saturating_sub(1));
        find.matches = matches;
    }

    /// Move to the match `delta` steps away and show it. Zero shows the current one.
    pub(super) fn find_step(&mut self, delta: isize) {
        let n = self.ui.find.matches.len();
        if n == 0 {
            return;
        }
        let current = (self.ui.find.current as isize + delta).rem_euclid(n as isize) as usize;
        self.ui.find.current = current;
        let m = self.ui.find.matches[current].clone();
        if self.current_slide_id() != Some(m.slide_id) {
            self.select_slide(m.slide_id);
        }
        if let Some(id) = m.shape_id {
            canvas_edit::select(self, [id]);
        }
    }

    pub(super) fn find_replace_all(&mut self) -> Result<()> {
        let find = &self.ui.find;
        anyhow::ensure!(!find.query.is_empty(), "Enter text to find");
        let edit = PptxEdit::ReplaceText {
            find: find.query.clone(),
            replace: find.replace.clone(),
        };
        let label = ActionId::ReplaceText.label(self.ui.ko);
        if self.apply_labeled_edits(&[edit], Some(label), None)? {
            self.toasts.success(label);
        }
        self.find_refresh();
        Ok(())
    }

    /// One row per find bar line: the label, the text, and whether it has focus.
    fn find_rows(find: &FindReplaceState, ko: bool) -> Vec<(String, &str, bool)> {
        let mut rows = vec![(
            ActionId::FindText.label(ko).to_owned(),
            find.query.as_str(),
            find.focused && !find.focus_replace,
        )];
        if find.replace_open {
            rows.push((
                ActionId::ReplaceText.label(ko).into(),
                &find.replace,
                find.focused && find.focus_replace,
            ));
        }
        rows
    }
}

/// The map a repainted layer records into: scratch while the live hit map is kept.
fn hit_target<'a>(
    keep: bool,
    scratch: &'a mut HitMap<StudioHit>,
    layer: &'a mut HitMap<StudioHit>,
) -> &'a mut HitMap<StudioHit> {
    let map = if keep { scratch } else { layer };
    map.clear();
    map
}

/// Divider columns sit over the pane edges, so they win the hit test there.
fn push_divider_hits(layout: &StudioLayout, hits: &mut HitMap<StudioHit>) {
    if let Some(x) = layout.filmstrip_divider_x {
        let left = layout.left;
        hits.push(
            Rect::new(x, left.y, 1, left.height),
            StudioHit::FilmstripDivider,
        );
    }
    if let Some(x) = layout.right_drawer_divider_x {
        let drawer = layout.right_drawer;
        hits.push(
            Rect::new(x, drawer.y, 1, drawer.height),
            StudioHit::RightDrawerDivider,
        );
    }
}

/// The find bar on either backend: a labeled input per row and a close box.
/// Returns the caret cell.
fn paint_find_bar(
    g: &mut impl dialogs::Surface,
    view: &StudioFrameView<'_>,
    hits: &mut HitMap<StudioHit>,
) -> Option<(u16, u16)> {
    use dialogs::Role;
    let area = view.layout.find_bar;
    g.fill(area, Role::Bar);
    let rows = StudioApp::find_rows(&view.ui.find, view.ui.ko);
    let mut cursor = None;
    for (i, (mut row, (label, value, focused))) in area.rows().zip(rows).enumerate() {
        let input = if i == 0 {
            StudioHit::FindInput
        } else {
            StudioHit::ReplaceInput
        };
        hits.push(row, input);
        let lead = dialogs::take_left(&mut row, label.width() as u16 + 2);
        let margin = ratatui::layout::Margin::new(1, 0);
        g.text(
            lead.inner(margin),
            &label,
            Role::Label {
                focused,
                error: false,
            },
        );
        if i == 0 {
            let take = |row: &mut Rect, label: &str| -> Option<Rect> {
                let w = label.width() as u16;
                (row.width > w + 6).then(|| {
                    row.width -= w;
                    Rect::new(row.right(), row.y, w, 1)
                })
            };
            let label_role = |active| Role::Label {
                focused: active,
                error: false,
            };
            if let Some(close) = take(&mut row, " × ") {
                g.text(close, " × ", label_role(false));
                hits.push(close, StudioHit::FindClose);
            }
            for (text, hit, active) in [
                (" ▼ ", StudioHit::FindNext, false),
                (" ▲ ", StudioHit::FindPrev, false),
                (" \\b ", StudioHit::FindToggleWord, view.ui.find.whole_word),
                (
                    " Aa ",
                    StudioHit::FindToggleCase,
                    view.ui.find.case_sensitive,
                ),
            ] {
                if let Some(btn) = take(&mut row, text) {
                    g.text(btn, text, label_role(active));
                    hits.push(btn, hit);
                }
            }
            if !view.ui.find.query.is_empty() {
                let total = view.ui.find.matches.len();
                let cur = if total == 0 {
                    0
                } else {
                    view.ui.find.current.min(total - 1) + 1
                };
                let count = format!(" {cur}/{total} ");
                if let Some(r) = take(&mut row, &count) {
                    g.text(r, &count, label_role(false));
                }
            }
        } else {
            let (one, all) = if view.ui.ko {
                (" 바꾸기 ", " 모두 ")
            } else {
                (" Replace ", " All ")
            };
            for (text, hit) in [
                (all, StudioHit::FindReplaceAll),
                (one, StudioHit::FindReplaceOne),
            ] {
                let w = text.width() as u16;
                if row.width > w + 6 {
                    row.width -= w;
                    let btn = Rect::new(row.right(), row.y, w, 1);
                    g.text(
                        btn,
                        text,
                        Role::Label {
                            focused: false,
                            error: false,
                        },
                    );
                    hits.push(btn, hit);
                }
            }
        }
        g.fill(row, Role::Value { focused });
        cursor =
            dialogs::edit_line(g, view.editor, row.inner(margin), value, "", focused).or(cursor);
    }
    cursor
}

/// Bold, italic and underline across the text runs of the shapes in `ids`.
fn text_states_for(shapes: &[ShapeNode], ids: &[u32]) -> [TriState; 3] {
    if ids.is_empty() {
        return Default::default();
    }
    let styles: Vec<&TextStyle> = shapes
        .iter()
        .filter(|s| ids.contains(&s.id))
        .filter_map(|s| match &s.kind {
            ShapeKind::Shape { text: Some(t), .. } => Some(t),
            _ => None,
        })
        .flat_map(|t| &t.paragraphs)
        .flat_map(|p| &p.runs)
        .map(|r| &r.style)
        .collect();
    [
        TriState::from_values(styles.iter().map(|s| s.bold == Some(true))),
        TriState::from_values(styles.iter().map(|s| s.italic == Some(true))),
        TriState::from_values(
            styles
                .iter()
                .map(|s| s.underline.as_deref().is_some_and(|u| u != "none")),
        ),
    ]
}

/// The contextual ribbon for shape `id`, searched through groups like [`selected_shape`].
fn shape_focus(shapes: &[ShapeNode], id: u32) -> Option<FocusContext> {
    shapes.iter().find_map(|s| {
        if s.id == id {
            Some(match &s.kind {
                ShapeKind::GraphicFrame(GraphicFrameKind::Table(_)) => FocusContext::Table,
                ShapeKind::GraphicFrame(GraphicFrameKind::Chart(_)) => FocusContext::Chart,
                ShapeKind::Picture { .. } => FocusContext::Picture,
                _ => FocusContext::Shape,
            })
        } else if let ShapeKind::Group { children, .. } = &s.kind {
            shape_focus(children, id)
        } else {
            None
        }
    })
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
        InsertChart | InsertPicture => (20, 20, 60, 60),
        InsertConnector => (35, 45, 30, 10),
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

fn add_shape(slide_id: u32, xfrm: Transform2D, action: ActionId, text: TextBody) -> PptxEdit {
    use ActionId::*;
    let preset = match action {
        InsertEllipse => "ellipse",
        InsertArrow => "rightArrow",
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
        raw_xfrm: Some(xfrm),
        effective_xfrm: None,
        xml_span: Default::default(),
        style: None,
        locks: Default::default(),
        kind: ShapeKind::Shape {
            geom: Some(ShapeGeom::Preset {
                name: preset.into(),
                av_lst: vec![],
            }),
            fill: if matches!(action, EditTitle | EditBody | InsertTextBox) {
                FillSpec::None
            } else {
                accent()
            },
            line: None,
            effects: Default::default(),
            text: Some(Box::new(text)),
        },
    };
    PptxEdit::AddShape {
        slide_id,
        shape: Box::new(shape),
    }
}

impl StudioApp {
    fn insert(&mut self, action: ActionId) -> Result<()> {
        use ActionId::*;
        let deck = self.session.deck();
        let slide_id = self.current_slide_id().context("No slide selected")?;
        let size = &deck.summary().slide_size;
        let shapes = deck.shapes(slide_id)?;
        let bounds = placement(size, action);
        let xfrm = canvas_edit::free_placement(&shapes, size, bounds.ext_cx, bounds.ext_cy);
        let edit = match action {
            InsertPicture => {
                let path = self.scope.resolve(&self.draft)?;
                const LIMIT: u64 = 64 * 1024 * 1024;
                let mut bytes = Vec::new();
                std::fs::File::open(path)?
                    .take(LIMIT + 1)
                    .read_to_end(&mut bytes)?;
                anyhow::ensure!(bytes.len() as u64 <= LIMIT, "Image exceeds 64 MiB");
                PptxEdit::AddPicture {
                    slide_id,
                    bytes,
                    xfrm,
                    alt_desc: None,
                    svg_bytes: None,
                    alt_title: None,
                    crop: None,
                    effects: Default::default(),
                }
            }
            InsertConnector => {
                let mut ends = shapes
                    .iter()
                    .filter(|s| self.manip.selected_ids.contains(&s.id))
                    .filter_map(|s| Some((s.id, canvas_edit::transform(s)?)));
                let (mut start_cxn, mut end_cxn) = (None, None);
                let mut line = xfrm;
                if let (Some((a, from)), Some((b, to))) = (ends.next(), ends.next()) {
                    let center = |t: Transform2D| (t.off_x + t.ext_cx / 2, t.off_y + t.ext_cy / 2);
                    let ((x, y), (u, v)) = (center(from), center(to));
                    let (sx, sy, ex, ey, i, j) = if (u - x).abs() >= (v - y).abs() {
                        let d = if u >= x { 1 } else { -1 };
                        (
                            x + d * from.ext_cx / 2,
                            y,
                            u - d * to.ext_cx / 2,
                            v,
                            2 + d,
                            2 - d,
                        )
                    } else {
                        let d = if v >= y { 1 } else { -1 };
                        (
                            x,
                            y + d * from.ext_cy / 2,
                            u,
                            v - d * to.ext_cy / 2,
                            1 + d,
                            1 - d,
                        )
                    };
                    start_cxn = Some((a, i as u32));
                    end_cxn = Some((b, j as u32));
                    line = Transform2D {
                        off_x: sx.min(ex),
                        off_y: sy.min(ey),
                        ext_cx: (ex - sx).abs().max(1),
                        ext_cy: (ey - sy).abs().max(1),
                        flip_h: ex < sx,
                        flip_v: ey < sy,
                        ..Default::default()
                    };
                }
                let name = action.label(self.ui.ko).into();
                add_connector(slide_id, name, line, None, (start_cxn, end_cxn))
            }
            InsertTextBox => add_shape(slide_id, xfrm, action, text_body("", false)),
            _ => add_shape(slide_id, xfrm, action, canvas_edit::rounded_text()),
        };
        self.apply_deck_edits(&[edit], None)?;
        let id = self
            .session
            .deck()
            .shapes(slide_id)?
            .last()
            .context("Missing inserted shape")?
            .id;
        canvas_edit::select(self, [id]);
        if action == InsertTextBox {
            canvas_edit::begin_new_textbox(self, slide_id, id)?;
        }
        Ok(())
    }

    /// Insert shape gallery preset `preset` at a free spot and select it.
    /// Line presets become connectors.
    fn insert_preset(&mut self, preset: &'static str) -> Result<()> {
        let item = popovers::SHAPE_GALLERY.iter().find(|i| i.preset == preset);
        let name = item.map_or(preset, |i| if self.ui.ko { i.label_ko } else { i.label_en });
        let deck = self.session.deck();
        let slide_id = self.current_slide_id().context("No slide selected")?;
        let size = &deck.summary().slide_size;
        let bounds = placement(size, ActionId::InsertRect);
        let xfrm = canvas_edit::free_placement(
            &deck.shapes(slide_id)?,
            size,
            bounds.ext_cx,
            bounds.ext_cy,
        );
        let geom = Some(ShapeGeom::Preset {
            name: preset.into(),
            av_lst: vec![],
        });
        let edit = if item.is_some_and(|i| i.is_connector) {
            add_connector(slide_id, name.into(), xfrm, geom, (None, None))
        } else {
            let mut edit = add_shape(
                slide_id,
                xfrm,
                ActionId::InsertRect,
                canvas_edit::rounded_text(),
            );
            if let PptxEdit::AddShape { shape, .. } = &mut edit {
                shape.name = name.into();
                if let ShapeKind::Shape { geom: g, .. } = &mut shape.kind {
                    *g = geom;
                }
            }
            edit
        };
        self.apply_deck_edits(&[edit], None)?;
        let id = self
            .session
            .deck()
            .shapes(slide_id)?
            .last()
            .context("Missing inserted shape")?
            .id;
        canvas_edit::select(self, [id]);
        Ok(())
    }

    /// Table Layout commands on the cell or cell range being edited: rows and
    /// columns go in after it or are deleted, merges cover the range.
    fn table_command(&mut self, action: ActionId) -> Result<()> {
        use bitefoundry_pptx::tables;
        use ActionId::*;
        let (cell, range) = (self.ui.table_cell, self.ui.table_selection);
        if self.manip.text_draft.is_some() {
            canvas_edit::finish_text(self, true)?;
        }
        let slide_id = self.ui.selected_slide_id;
        let id = self
            .ui
            .selected_shape_id
            .or(cell.map(|c| c.0))
            .context("Select a table")?;
        let shape = selected_shape(self.session.deck().shapes(slide_id)?, id);
        let Some(ShapeKind::GraphicFrame(GraphicFrameKind::Table(mut table))) =
            shape.map(|s| s.kind)
        else {
            anyhow::bail!("Select a table")
        };
        let (a, b) = match (range, cell) {
            (Some((t, a, b)), _) if t == id => (a, b),
            (_, Some((t, r, c))) if t == id => ((r, c), (r, c)),
            _ => ((0, 0), (0, 0)),
        };
        let (r0, r1) = (a.0.min(b.0), a.0.max(b.0));
        let (c0, c1) = (a.1.min(b.1), a.1.max(b.1));
        let height = table.rows.get(r1).map_or(370_840, |r| r.height_emu);
        let width = table.cols_emu.get(c1).copied().unwrap_or(914_400);
        match action {
            TableInsertRow => tables::insert_row(&mut table, r1 + 1, height)?,
            TableInsertCol => tables::insert_col(&mut table, c1 + 1, width)?,
            TableDeleteRow => {
                anyhow::ensure!(r1 - r0 + 1 < table.rows.len(), "A table keeps one row");
                for r in (r0..=r1).rev() {
                    tables::delete_row(&mut table, r)?;
                }
            }
            TableDeleteCol => {
                anyhow::ensure!(
                    c1 - c0 + 1 < table.cols_emu.len(),
                    "A table keeps one column"
                );
                for c in (c0..=c1).rev() {
                    tables::delete_col(&mut table, c)?;
                }
            }
            TableMergeCells => tables::merge_cells(&mut table, r0, c0, r1 - r0 + 1, c1 - c0 + 1)?,
            _ => tables::unmerge_cells(&mut table, r0, c0)?,
        }
        let last = (table.rows.len() - 1, table.cols_emu.len() - 1);
        let edit = PptxEdit::SetTable {
            slide_id,
            shape_id: Some(id),
            xfrm: None,
            table,
        };
        canvas_edit::apply(self, &[edit], [id].into())?;
        self.ui.table_selection = None;
        self.ui.table_cell = cell.map(|(t, r, c)| (t, r.min(last.0), c.min(last.1)));
        Ok(())
    }
}

/// A connector end glued to (shape id, connection site).
type Glue = Option<(u32, u32)>;

/// A connector named `name` over `line`, glued to the given shape sites.
fn add_connector(
    slide_id: u32,
    name: String,
    line: Transform2D,
    geom: Option<ShapeGeom>,
    (start_cxn, end_cxn): (Glue, Glue),
) -> PptxEdit {
    PptxEdit::AddConnector {
        slide_id,
        shape: Box::new(ShapeNode {
            id: 0,
            name,
            alt_title: None,
            alt_desc: None,
            placeholder: None,
            raw_xfrm: Some(line),
            effective_xfrm: None,
            xml_span: Default::default(),
            style: None,
            locks: Default::default(),
            kind: ShapeKind::Connector {
                geom,
                line: Some(Box::new(LineSpec {
                    fill: accent(),
                    width_emu: Some(25400),
                    ..Default::default()
                })),
                start_cxn,
                end_cxn,
            },
        }),
    }
}

fn insert_table(slide_id: u32, xfrm: Transform2D, (rows, cols): (usize, usize)) -> PptxEdit {
    let (n, cols) = (rows.max(1), cols.max(1));
    let cell = TableCell {
        grid_span: 1,
        row_span: 1,
        h_merge: false,
        v_merge: false,
        text: text_body("", false),
        fill: FillSpec::Inherit,
        borders: Default::default(),
        ..Default::default()
    };
    let rows = (0..n)
        .map(|_| TableRow {
            height_emu: xfrm.ext_cy / n as i64,
            cells: vec![cell.clone(); cols],
        })
        .collect();
    let table = TableData {
        rows,
        cols_emu: vec![xfrm.ext_cx / cols as i64; cols],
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
        let narrow = Rect::new(0, 0, 79, 24);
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
    fn launch_display_honors_no_color_and_halfblock() -> Result<()> {
        use ratatui::{
            backend::{Backend, TestBackend},
            style::Color,
        };
        let Ok(mode) = std::env::var("PPTX_DISPLAY_TEST_CHILD") else {
            for value in ["1", ""] {
                let status = std::process::Command::new(std::env::current_exe()?)
                    .args([
                        "--exact",
                        "studio::tests::launch_display_honors_no_color_and_halfblock",
                    ])
                    .env(
                        "PPTX_DISPLAY_TEST_CHILD",
                        if value.is_empty() {
                            "halfblock"
                        } else {
                            "mono"
                        },
                    )
                    .env("NO_COLOR", value)
                    .status()?;
                assert!(status.success());
            }
            return Ok(());
        };
        let mono = mode == "mono";
        let mut app = StudioApp::blank(false, false)?;
        Display::default().probe(
            &mut app,
            if mono {
                ProtocolArg::Auto
            } else {
                ProtocolArg::Halfblock
            },
        );
        assert_eq!(app.no_color, mono);
        assert!(app.text_ui);
        let mut term = Terminal::new(TestBackend::new(120, 40))?;
        term.draw(|frame| app.draw_text(frame).unwrap())?;
        let buf = term.backend().buffer();
        let text: String = buf.content.iter().map(|c| c.symbol()).collect();
        assert!(text.contains("Text View") && !text.contains("F6 Pixel"));
        if mono {
            assert!(buf
                .content
                .iter()
                .all(|c| c.fg == Color::Reset && c.bg == Color::Reset));
            let mut bytes = Vec::new();
            CrosstermBackend::new(&mut bytes).draw(
                buf.content
                    .iter()
                    .enumerate()
                    .map(|(i, c)| ((i % 120) as u16, (i / 120) as u16, c)),
            )?;
            let ansi = std::str::from_utf8(&bytes)?;
            for seq in ansi.split("\x1b[").skip(1) {
                let end = seq.find(|c: char| c.is_ascii_alphabetic()).unwrap();
                if seq.as_bytes()[end] == b'm' {
                    for code in seq[..end].split(';').filter_map(|s| s.parse::<u8>().ok()) {
                        assert!(!matches!(code, 30..=49 | 58 | 90..=107), "color SGR {seq}");
                    }
                }
            }
        }
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        input::handle_event(
            &mut app,
            Event::Key(KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE)),
            buf.area,
        );
        assert!(app.text_ui);
        let toast = app.frame_view().toast.unwrap().0;
        assert_eq!(
            toast,
            if mono {
                "NO_COLOR uses text view"
            } else {
                "Halfblock uses text view"
            }
        );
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
        for action in [InsertTextBox, InsertRect, InsertRoundRect, InsertEllipse] {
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
        popovers::table_grid_insert(&mut app, 3, 3)?;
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
        // An existing target asks first and stays untouched until confirmed.
        assert!(!app.commit_active_edit());
        assert_eq!(std::fs::read(&existing)?, b"original");
        assert!(matches!(
            &app.ui.edit_mode,
            EditMode::Dialog(d) if d.kind == dialogs::DialogKind::SaveOverwriteConsent
        ));
        app.finish_dialog(DialogOutcome::Cancel);
        assert_eq!(std::fs::read(&existing)?, b"original");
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
        // Normal text view defers building SlideScene (and scanning OS fonts) until needed.
        assert!(view.scene.is_none());
        assert!(!app.fonts.is_system_loaded());
        app.ensure_scene(app.ui.selected_slide_id)?;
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
        // F8 switches the UI language only. Shift+Space owns the IME.
        assert!(app.ui.ko && !app.editor.hangul && app.frame_view().styles.tokens().is_light);
        app.perform_action(OpenPalette);
        let EditMode::Palette(palette) = &app.ui.edit_mode else {
            panic!("palette expected")
        };
        assert_eq!(palette.entries.len(), 175);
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

    #[test]
    fn fonts_load_lazily_and_f6_lock_follows_the_probe() -> Result<()> {
        let mut fonts = StudioFonts::empty();
        assert!(!fonts.is_system_loaded() && fonts.font_gen() == 0);
        assert!(fonts.ensure_system_loaded());
        assert!(fonts.is_system_loaded() && fonts.font_gen() == 1);
        assert!(!fonts.ensure_system_loaded() && fonts.font_gen() == 1);
        let mut app =
            StudioApp::new_with_fonts(DeckSession::blank()?, true, false, StudioFonts::empty());
        Display::default().probe(&mut app, ProtocolArg::Halfblock);
        app.check_korean_font();
        assert!(app.text_ui && app.f6_locked && !app.fonts.is_system_loaded());
        assert!(app.toasts.current().is_none());
        app.perform_action(ToggleTextUi);
        assert!(app.text_ui);
        let mut app = StudioApp::blank(false, true)?;
        assert!(!app.fonts.is_system_loaded() && !app.f6_locked);
        app.perform_action(ToggleTextUi);
        assert!(!app.text_ui);
        Ok(())
    }

    #[test]
    fn missing_glyphs_banner_follows_the_canvas_below_other_messages() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let scope = PathScope::new(Some(dir.path()))?;
        for (op, args) in [
            ("new", serde_json::json!({"path":"a.pptx"})),
            (
                "shape",
                serde_json::json!({"path":"a.pptx","action":"add","slide_id":256,"text":"\u{378}"}),
            ),
        ] {
            crate::api::execute(&scope, op, &args, 32000)?;
        }
        let open = || DeckSession::open(dir.path().join("a.pptx"));
        let (area, cell) = (Rect::new(0, 0, 160, 50), (10, 20));
        let mut app = StudioApp::new(open()?, false, false);
        let mut compositor = PixelCompositor::default();
        let mut paint = |app: &mut StudioApp, slots| {
            let proto = TerminalImageProtocol::Kitty;
            app.paint_internal(&mut compositor, proto, cell, area, slots, None, false)
                .unwrap();
            let status = compositor.region(SLOT_STATUS).present_rgba().to_vec();
            (app.frame_view().toast.map(|t| t.0), status)
        };
        app.toasts.error("File changed on disk");
        let (message, conflict) = paint(&mut app, DirtySlots::ALL);
        assert_eq!(message.unwrap(), "File changed on disk");
        // The toast expires, which repaints the status bar and nothing else.
        assert!(app.toasts.tick(Instant::now() + Duration::from_secs(3600)));
        let (message, banner) = paint(&mut app, DirtySlots::STATUS);
        assert!(message.unwrap().contains("--font-dir"));
        assert_ne!(banner, conflict);
        // It stays, except while a tooltip needs its place.
        assert_eq!(paint(&mut app, DirtySlots::ALL).1, banner);
        app.ui.hover = Some(StudioHit::Action(OpenPalette));
        assert!(app.frame_view().toast.is_none());
        app.ui.hover = None;
        // Fixing the text clears it, though only the canvas was marked for repainting.
        let (shapes, inherit) = app.session.deck().shapes_with_inheritance(256)?;
        let mut fixed = shapes.last().unwrap().clone();
        let ShapeKind::Shape {
            text: Some(text), ..
        } = &mut fixed.kind
        else {
            panic!("text box")
        };
        text.paragraphs[0].runs[0].text = "fixed".into();
        let scene = &mut app.scene.as_mut().unwrap().2;
        let deck = app.session.deck();
        assert!(scene.rebuild_shape(deck, &mut app.fonts.fonts, &inherit, &fixed)?);
        let (message, clear) = paint(&mut app, DirtySlots::CANVAS);
        assert!(message.is_none() && clear != banner);
        // Text view draws with the terminal's fonts.
        let mut app = StudioApp::new(open()?, false, true);
        app.ensure_scene(256)?;
        assert!(app.frame_view().toast.is_none());
        Ok(())
    }

    #[test]
    fn a_studio_without_fonts_says_how_to_get_some() -> Result<()> {
        const KR: &[u8] = include_bytes!("../../tests/fixtures/deck_kr.pptx");
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("kr.pptx");
        std::fs::write(&path, KR)?;
        for session in [DeckSession::blank()?, DeckSession::open(&path)?] {
            let fonts = StudioFonts::with_fonts(empty_font_system(), true);
            let mut app = StudioApp::new_with_fonts(session, true, false, fonts);
            let told = |app: &StudioApp| {
                let message = &app.toasts.current().unwrap().message;
                assert!(
                    message.contains("Install a font") && message.contains("--font-dir"),
                    "{message}"
                );
            };
            app.check_korean_font();
            assert!(app.toasts.is_empty() && app.require_fonts().is_err());
            let area = Rect::new(0, 0, 120, 40);
            assert!(app.render_pixel_rgba(area, (10, 20)).is_none());
            told(&app);
            // A slide show in the terminal's cells ends, and the deck stays open.
            app.toasts.clear();
            app.start_slideshow(false);
            let mut term = Terminal::new(ratatui::backend::TestBackend::new(120, 40))?;
            term.draw(|frame| app.draw_text(frame).unwrap())?;
            assert!(app.ui.slideshow.is_none());
            told(&app);
        }
        Ok(())
    }

    #[test]
    fn slide_epochs_bump_only_the_edited_slide() -> Result<()> {
        let mut app = StudioApp::blank(false, true)?;
        app.perform_action(NewSlide);
        let [a, b] = [0, 1].map(|i| app.session.deck().slides()[i].slide_id);
        let (base, media, font) = (app.slide_epoch_base, app.media_epoch, app.font_part_epoch);
        let hide = PptxEdit::SetSlideHidden {
            slide_id: a,
            hidden: true,
        };
        app.apply_deck_edits(&[hide], None)?;
        let edited = app.frame_view().slide_epoch(a);
        assert!(edited > base);
        assert_eq!(app.frame_view().slide_epoch(b), base);
        assert_eq!(
            (app.slide_epoch_base, app.media_epoch, app.font_part_epoch),
            (base, media, font)
        );
        app.perform_action(Undo);
        let undone = app.frame_view().slide_epoch(a);
        assert!(undone > edited && app.media_epoch == media);
        app.perform_action(NewSlide);
        assert!(app.slide_epoch_base > undone && app.media_epoch > media);
        assert!(app.font_part_epoch > font, "presentation.xml changed");
        assert_eq!(app.frame_view().slide_epoch(a), app.slide_epoch_base);
        Ok(())
    }

    #[test]
    fn reload_resets_session_caches() -> Result<()> {
        let d = tempfile::tempdir()?;
        let path = d.path().join("r.pptx");
        DeckSession::blank()?.save_as(&path, SaveOptions::default())?;
        let mut app = StudioApp::new(DeckSession::open(&path)?, false, true);
        app.prepare_active_slide();
        app.ui.find.query = "x".into();
        app.find_refresh();
        app.canvas_cache.pixmap = tiny_skia::Pixmap::new(1, 1);
        let (session, media, base) = (app.session_id, app.media_epoch, app.slide_epoch_base);
        assert!(app.active_slide.is_some() && app.find_corpus.is_some());
        app.reload_deck()?;
        assert!(app.session_id != session && app.media_epoch != media);
        assert!(app.slide_epoch_base > base && app.canvas_cache.pixmap.is_none());
        assert!(app.active_slide.is_none() && app.find_corpus.is_none());
        Ok(())
    }

    #[test]
    fn partial_paint_keeps_other_slots_hits_and_caret() -> Result<()> {
        fn paint(
            app: &mut StudioApp,
            c: &mut StudioCompositor,
            slots: DirtySlots,
        ) -> Option<Option<(u16, u16)>> {
            let kitty = TerminalImageProtocol::Kitty;
            app.paint_internal(
                c,
                kitty,
                (7, 14),
                Rect::new(0, 0, 110, 32),
                slots,
                None,
                false,
            )
        }
        let mut app = StudioApp::blank(false, false)?;
        let mut c = StudioCompositor::default();
        app.perform_action(EditNotes);
        let caret = paint(&mut app, &mut c, DirtySlots::ALL).unwrap();
        assert!(caret.is_some());
        let hits = app.hits.entries().to_vec();
        // A fresh canvas paint would overwrite this sentinel.
        c.region_mut(SLOT_CANVAS).base_rgba[..4].copy_from_slice(&[1, 2, 3, 255]);
        assert_eq!(paint(&mut app, &mut c, DirtySlots::TOP), Some(caret));
        assert_eq!(&c.region(SLOT_CANVAS).base_rgba[..4], &[1, 2, 3, 255]);
        assert_eq!(app.hits.entries(), hits.as_slice());
        assert_eq!(paint(&mut app, &mut c, DirtySlots::LEFT), Some(caret));
        app.hits.clear();
        app.preserve_hits = true;
        paint(&mut app, &mut c, DirtySlots::TOP);
        assert_eq!(app.hits.len(), 0, "kept, not rebuilt");
        paint(&mut app, &mut c, DirtySlots::TOP);
        assert_eq!(app.hits.entries(), hits.as_slice());
        Ok(())
    }

    #[test]
    fn find_corpus_is_reused_until_the_deck_changes() -> Result<()> {
        fn find(app: &mut StudioApp, query: &str) -> usize {
            app.ui.find.query = query.into();
            app.find_refresh();
            app.ui.find.matches.len()
        }
        let mut app = StudioApp::blank(false, true)?;
        app.perform_action(NewSlide);
        app.perform_action(EditTitle);
        app.draft = "Alpha beta".into();
        app.commit_inline_edit();
        assert_eq!(find(&mut app, "ALPHA"), 1);
        let corpus = app.find_corpus.as_ref().unwrap().entries.as_ptr();
        assert_eq!(find(&mut app, "beta"), 1);
        assert_eq!(app.ui.find.matches[0].snippet, "Alpha beta");
        assert_eq!(app.find_corpus.as_ref().unwrap().entries.as_ptr(), corpus);
        app.ui.find.case_sensitive = true;
        assert_eq!(find(&mut app, "ALPHA"), 0);
        app.ui.find.current = 3;
        assert_eq!((find(&mut app, ""), app.ui.find.current), (0, 0));
        app.perform_action(Undo);
        assert!(app.find_corpus.is_none());
        app.ui.find.case_sensitive = false;
        assert_eq!(find(&mut app, "alpha"), 0);
        Ok(())
    }

    #[test]
    fn text_ui_draw_and_edit_never_scan_system_fonts() -> Result<()> {
        use ratatui::backend::TestBackend;
        let mut app = StudioApp::blank(false, true)?;
        assert!(!app.fonts.is_system_loaded());
        let mut term = Terminal::new(TestBackend::new(100, 30))?;
        term.draw(|f| app.draw_text(f).unwrap())?;
        assert!(!app.fonts.is_system_loaded());
        app.perform_action(EditTitle);
        app.draft = "Zero scan".into();
        app.commit_inline_edit();
        term.draw(|f| app.draw_text(f).unwrap())?;
        assert!(!app.fonts.is_system_loaded());
        assert_eq!(
            app.session.deck().slides()[0].title.as_deref(),
            Some("Zero scan")
        );
        app.render_pixel_rgba(Rect::new(0, 0, 100, 30), (8, 16))
            .unwrap();
        assert!(app.fonts.is_system_loaded());
        Ok(())
    }

    #[test]
    fn sequential_damage_matches_full_paint_without_ghosting() -> Result<()> {
        use ratatui::crossterm::event::{
            KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };
        let mut app = StudioApp::blank(false, false)?;
        for _ in 0..4 {
            app.perform_action(NewSlide);
        }
        app.select_slide_by_index(0);
        let mut display = Display::default();
        display.caps.protocol = TerminalImageProtocol::Kitty;
        display.caps.cell_px = (8, 16);
        let area = Rect::new(0, 0, 120, 36);
        let mut out = Vec::new();
        let snapshot = |comp: &StudioCompositor| -> Vec<u8> {
            let (w, h) = (usize::from(area.width) * 8, usize::from(area.height) * 16);
            let mut img = vec![0; w * h * 4];
            for s in 0..SLOT_KITTY_BASES.len() {
                let r = comp.region(s);
                if r.rect.is_empty() {
                    continue;
                }
                let (x, y, bw) = (
                    usize::from(r.rect.x) * 8 * 4,
                    usize::from(r.rect.y) * 16,
                    usize::from(r.rect.width) * 8 * 4,
                );
                for (i, row) in r.present_rgba().chunks_exact(bw).enumerate() {
                    img[(i + y) * w * 4 + x..(i + y) * w * 4 + x + bw].copy_from_slice(row);
                }
            }
            img
        };
        let assert_matches_full = |app: &mut StudioApp, comp: &StudioCompositor, label: &str| {
            let actual = snapshot(comp);
            let mut fresh = StudioCompositor::default();
            app.paint_pixel_regions(&mut fresh, TerminalImageProtocol::Kitty, (8, 16), area)
                .unwrap();
            assert_eq!(actual, snapshot(&fresh), "pixel mismatch at {label}");
        };
        let step = |app: &mut StudioApp, d: &mut Display, ev: Event, out: &mut Vec<u8>| {
            app.dirty_slots_recorded = false;
            let outcome = input::handle_event(app, ev, area);
            if outcome != InputOutcome::Ignored && !app.dirty_slots_recorded {
                app.mark_dirty(DirtySlots::ALL);
            }
            d.draw(app, area, outcome, out).unwrap();
            out.clear();
        };
        // First draw renders at most 3 thumbnails and queues LEFT for the remainder.
        display.draw(&mut app, area, InputOutcome::Base, &mut out)?;
        out.clear();
        while !app.dirty_slots.is_empty() {
            let slots = app.dirty_slots;
            assert_eq!(slots, DirtySlots::LEFT);
            display.draw(&mut app, area, InputOutcome::Base, &mut out)?;
            out.clear();
        }
        assert_matches_full(&mut app, &display.compositor, "thumbs_done");
        // Hover ribbon A -> B -> canvas stage (no ghosting on TOP or STATUS).
        let a = app
            .hits
            .find_rect(|h| *h == StudioHit::Action(NewSlide))
            .unwrap();
        let b = app
            .hits
            .find_rect(|h| *h == StudioHit::Action(Save))
            .unwrap();
        let mv = |x, y| {
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Moved,
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            })
        };
        step(&mut app, &mut display, mv(a.x, a.y), &mut out);
        assert_matches_full(&mut app, &display.compositor, "hover_a");
        step(&mut app, &mut display, mv(b.x, b.y), &mut out);
        assert_matches_full(&mut app, &display.compositor, "hover_b");
        let canvas = app.layout.canvas;
        step(
            &mut app,
            &mut display,
            mv(canvas.x + 2, canvas.y + 2),
            &mut out,
        );
        assert_matches_full(&mut app, &display.compositor, "hover_away");
        // Plain click release on empty canvas must not bump scene_gen.
        let gen_before = app.scene_gen;
        step(
            &mut app,
            &mut display,
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: canvas.x + 1,
                row: canvas.y + 1,
                modifiers: KeyModifiers::NONE,
            }),
            &mut out,
        );
        step(
            &mut app,
            &mut display,
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: canvas.x + 1,
                row: canvas.y + 1,
                modifiers: KeyModifiers::NONE,
            }),
            &mut out,
        );
        assert_eq!(app.scene_gen, gen_before);
        // Non-dim ShapeGallery popover open -> Down -> Esc.
        app.perform_action(ShapeGallery);
        app.mark_dirty(DirtySlots::ALL);
        display.draw(&mut app, area, InputOutcome::Base, &mut out)?;
        assert_matches_full(&mut app, &display.compositor, "popover_open");
        step(
            &mut app,
            &mut display,
            Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            &mut out,
        );
        assert_matches_full(&mut app, &display.compositor, "popover_move");
        step(
            &mut app,
            &mut display,
            Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            &mut out,
        );
        assert_matches_full(&mut app, &display.compositor, "popover_close");
        // Dimmed Export modal open -> type -> Esc.
        app.perform_action(ExportPdf);
        app.mark_dirty(DirtySlots::ALL);
        display.draw(&mut app, area, InputOutcome::Base, &mut out)?;
        assert_matches_full(&mut app, &display.compositor, "export_open");
        step(
            &mut app,
            &mut display,
            Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            &mut out,
        );
        assert_matches_full(&mut app, &display.compositor, "export_type");
        step(
            &mut app,
            &mut display,
            Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            &mut out,
        );
        assert_matches_full(&mut app, &display.compositor, "export_close");
        // 400% zoom + pan matches full paint and Esc bumps scene_gen.
        app.ui.zoom_fit = false;
        app.ui.zoom = 4.0;
        app.ui.pan_pt = [120.0, 80.0];
        app.mark_dirty(DirtySlots::CANVAS | DirtySlots::STATUS);
        display.draw(&mut app, area, InputOutcome::Base, &mut out)?;
        assert_matches_full(&mut app, &display.compositor, "zoom_400_pan");
        let g = app.scene_gen;
        app.cancel_inline_edit();
        assert_ne!(app.scene_gen, g);
        Ok(())
    }

    #[test]
    fn overflow_popover_hits_match_menu_items() -> Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        let area = Rect::new(0, 0, 80, 28);
        let mut c = StudioCompositor::default();
        app.paint_pixel_regions(&mut c, TerminalImageProtocol::Kitty, (8, 16), area)
            .unwrap();
        let expected =
            chrome::popover_items(&app.frame_view(), &app.hits, Some(&app.fonts.fonts)).len();
        assert_eq!(expected, 0);
        app.toggle_menu(RibbonPopover::Overflow);
        app.paint_pixel_regions(&mut c, TerminalImageProtocol::Kitty, (8, 16), area)
            .unwrap();
        let dispatched = app.menu_items().len();
        let rendered = app
            .hits
            .entries()
            .iter()
            .filter(|(_, h)| matches!(h, StudioHit::PopoverItem(_)))
            .count();
        assert!(dispatched > 0, "narrow ribbon should have overflow items");
        assert_eq!(rendered, dispatched);
        Ok(())
    }

    #[test]
    fn ui_deadline_sleeps_when_idle_and_wakes_for_slideshow_timers() -> Result<()> {
        fn show(app: &mut StudioApp) -> &mut SlideshowState {
            app.ui.slideshow.as_mut().unwrap()
        }
        let ms = Duration::from_millis;
        let at = |app: &StudioApp, now: Instant| next_ui_deadline(now, app, None, None);
        let mut app = StudioApp::blank(false, true)?;
        let now = Instant::now();
        assert_eq!(at(&app, now), None);
        let frame = Some(now + ms(5));
        assert_eq!(next_ui_deadline(now, &app, frame, None), frame);
        app.start_slideshow(false);
        assert_eq!(at(&app, now), None);
        // A transition repaints about 60 times a second until it ends.
        show(&mut app).transition_started = Some(now);
        show(&mut app).transition_dur_ms = 500;
        assert_eq!(at(&app, now), Some(now + ms(16)));
        assert_eq!(at(&app, now + ms(600)), None);
        show(&mut app).transition_started = None;
        show(&mut app).anim_due = Some(now + ms(300));
        assert_eq!(at(&app, now), Some(now + ms(300)));
        show(&mut app).anim_due = None;
        // Automatic advance waits out a blank screen, a paused timer and the grid.
        show(&mut app).slide_entered_at = now;
        show(&mut app).advance_ms = Some(2000);
        assert_eq!(at(&app, now), Some(now + ms(2000)));
        show(&mut app).blackout = true;
        assert_eq!(at(&app, now), None);
        show(&mut app).blackout = false;
        show(&mut app).timer_paused = true;
        assert_eq!(at(&app, now), None);
        show(&mut app).timer_paused = false;
        show(&mut app).grid_open = true;
        assert_eq!(at(&app, now), None);
        show(&mut app).grid_open = false;
        show(&mut app).advance_ms = None;
        // The presenter clock wakes on its next whole second.
        let s = show(&mut app);
        s.presenter_hud = true;
        s.timer_accum_ms = 250;
        s.timer_resumed_at = Some(now);
        assert_eq!(at(&app, now), Some(now + ms(750)));
        show(&mut app).timer_paused = true;
        assert_eq!(at(&app, now), None);
        Ok(())
    }

    #[test]
    fn shape_attribute_patches_hide_rename_undo_and_respect_read_only() -> Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        app.perform_action(InsertRect);
        let id = app.ui.selected_shape_id.context("inserted shape")?;
        let (slide_id, part) = {
            let s = &app.session.deck().slides()[0];
            (s.slide_id, s.part_path.clone())
        };
        let name = |app: &StudioApp| -> Result<String> {
            let shapes = app.session.deck().shapes(slide_id)?;
            Ok(shapes
                .into_iter()
                .find(|s| s.id == id)
                .context("shape")?
                .name)
        };
        let hidden = |app: &StudioApp| crate::render::hidden_shape_ids(app.session.deck(), &part);
        let before = name(&app)?;
        let hide = [("hidden", Some("1")), ("name", Some("Hidden box"))];
        assert!(app
            .patch_shape_attrs(&part, id + 100, &hide, "Hide")
            .is_err());
        assert!(app.patch_shape_attrs(&part, id, &hide, "Hide")?);
        assert_eq!(hidden(&app), BTreeSet::from([id]));
        assert_eq!(name(&app)?, "Hidden box");
        assert_eq!(app.session.undo_label(), Some("Hide"));
        assert!(app.dirty);
        app.perform_action(Undo);
        assert!(hidden(&app).is_empty());
        assert_eq!(name(&app)?, before);
        app.perform_action(Redo);
        assert!(app.patch_shape_attrs(&part, id, &[("hidden", None)], "Show")?);
        assert!(hidden(&app).is_empty());
        assert_eq!(name(&app)?, "Hidden box");
        app.read_only = true;
        assert!(app.patch_shape_attrs(&part, id, &hide, "Hide").is_err());
        assert!(hidden(&app).is_empty());
        Ok(())
    }
}
