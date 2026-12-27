use super::{
    actions::{ActionId, FocusContext, RibbonTabId},
    dialogs::DialogState,
    layout::StudioLayout,
};
use crate::{
    export::{ExportOptions, PaperSize, PdfLayout},
    render::SlideScene,
};
use bitefoundry_media::TerminalImageProtocol;
use bitefoundry_pixel_ui::StudioPalette;
use bitefoundry_pptx::{AnimationNode, CommentEntry, PptxDeck, ShapeNode, TextStyle, Transform2D};
use bitefoundry_theme::{BrandAccent, SemanticStyles, ThemePickerState};
use bitefoundry_tui_chrome::{ConfirmSpec, Editor, PaletteState, ToastLevel};
use bitefoundry_tui_mouse::{DragDropState, PaneDividerDrag};
use ratatui::{layout::Rect, style::Color::Rgb};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::time::Instant;

pub const PPTX_BRAND: BrandAccent = BrandAccent {
    primary_light: Rgb(210, 71, 38),
    primary_dark: Rgb(249, 115, 22),
    secondary_light: Rgb(180, 83, 9),
    secondary_dark: Rgb(251, 191, 36),
    tertiary_light: Rgb(71, 85, 105),
    tertiary_dark: Rgb(148, 163, 184),
    pill_fg_light: Rgb(154, 52, 18),
    pill_bg_light: Rgb(255, 237, 213),
    pill_fg_dark: Rgb(254, 215, 170),
    pill_bg_dark: Rgb(83, 39, 22),
    pill_hover_fg_light: Rgb(124, 45, 18),
    pill_hover_bg_light: Rgb(254, 215, 170),
    pill_hover_fg_dark: Rgb(255, 247, 237),
    pill_hover_bg_dark: Rgb(124, 45, 18),
    selected_fg_light: Rgb(112, 38, 16),
    selected_bg_light: Rgb(255, 228, 214),
    selected_fg_dark: Rgb(255, 237, 213),
    selected_bg_dark: Rgb(94, 49, 31),
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DrawerKind {
    #[default]
    Files,
    Review,
    Audit,
    Format,
    Selection,
    Transitions,
    Animations,
}

/// What the editing area shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ViewMode {
    #[default]
    Normal,
    SlideSorter,
    SlideMaster,
    /// The slide alone, without chrome.
    Focus,
}

/// The pen of the Draw tab and the slideshow ink.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DrawTool {
    #[default]
    Select,
    Pen,
    Highlighter,
    Eraser,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RulerUnit {
    #[default]
    Cm,
    Inch,
}

/// A slideshow ink stroke in normalized slide coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct InkAnnotStroke {
    pub points_norm: Vec<[f32; 2]>,
    pub color: [u8; 4],
    pub width_px: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorTarget {
    Text,
    Fill,
    Outline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RibbonPopover {
    LayoutGallery,
    ThemeGallery,
    ShapeGallery,
    ArrangeMenu,
    ColorPicker(ColorTarget),
    FontPicker,
    FontSizePicker,
    Overflow,
    ContextMenu {
        x: u16,
        y: u16,
        slide_index: Option<usize>,
    },
    /// Rows and columns under the pointer, both zero-based.
    TableGridPicker {
        hover: (usize, usize),
    },
    TableStylePicker,
    PasteSpecialMenu,
}

#[derive(Debug, Clone, Default)]
pub struct RightDrawerState {
    pub kind: DrawerKind,
    pub width: Option<u16>,
    pub scroll: usize,
    pub query: String,
    pub file_hits: Vec<String>,
    pub selected: usize,
    /// The user picked a row, so the next key acts on it. An opened drawer only highlights one.
    pub row_selected: bool,
    /// The comment in the picked Review row.
    pub row_comment: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResizeHandle {
    NW,
    N,
    NE,
    E,
    SE,
    S,
    SW,
    W,
}

/// Gestures stay `Copy` so a drag can be read while the app is mutated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragKind {
    Move,
    Resize(ResizeHandle),
    Rotate,
    Marquee,
    /// Rubber-band a new shape with this preset geometry name.
    DrawShape(&'static str),
    AdjustHandle(usize),
    /// Path index and point index of a freeform vertex.
    Vertex(usize, usize),
    ConnectorEnd {
        start: bool,
    },
    /// Table shape id and the border index between two rows or columns.
    TableRowBorder(u32, usize),
    TableColBorder(u32, usize),
    Pan,
    /// Table shape id and the anchor cell.
    TableCellSelect(u32, usize, usize),
    /// Index into `guides_h_pt` or `guides_v_pt`.
    GuideH(usize),
    GuideV(usize),
    /// A guide pulled out of a ruler.
    NewGuideH,
    NewGuideV,
    DrawInk,
    SorterReorder(u32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnapGuide {
    pub vertical: bool,
    pub pos_pt: f32,
    pub start_pt: f32,
    pub end_pt: f32,
}

#[derive(Debug, Clone, Default)]
pub struct InPlaceTextDraft {
    pub shape_id: u32,
    pub paragraph_styles: Vec<TextStyle>,
    pub run_boundaries: Vec<(usize, TextStyle)>,
    pub plain: String,
    pub selection: Option<(usize, usize)>,
}

#[derive(Debug, Clone, Default)]
pub struct DirectManipState {
    pub selected_ids: BTreeSet<u32>,
    pub drag: Option<DragKind>,
    pub anchor_pt: [f32; 2],
    pub current_pt: [f32; 2],
    pub previews: BTreeMap<u32, Transform2D>,
    pub snap_guides: Vec<SnapGuide>,
    pub live_angle_deg: Option<f32>,
    pub text_draft: Option<InPlaceTextDraft>,
}

#[derive(Debug, Clone)]
pub struct ExportDialogState {
    pub layout: PdfLayout,
    pub dpi: u32,
    /// Index into the export dialog's format list:
    /// 0 = PDF, 1 = PNG, 2 = Markdown, 3 = Print, 4 = HTML, 5 = SVG.
    pub format_idx: usize,
    pub output_path: String,
    pub overwrite: bool,
    pub status_msg: Option<String>,
    pub skip_hidden: bool,
    pub paper_size: PaperSize,
    pub landscape: bool,
    /// Comma-separated slide numbers or ranges. Empty exports every slide.
    pub slide_ids_text: String,
    pub preview_page: usize,
    pub copies: u32,
}

impl Default for ExportDialogState {
    fn default() -> Self {
        let options = ExportOptions::default();
        Self {
            layout: options.layout,
            dpi: options.dpi,
            format_idx: 0,
            output_path: String::new(),
            overwrite: options.overwrite,
            status_msg: None,
            skip_hidden: options.skip_hidden,
            paper_size: options.paper_size,
            landscape: options.landscape,
            slide_ids_text: String::new(),
            preview_page: 0,
            copies: 1,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub enum EditMode {
    #[default]
    Normal,
    InlineText {
        shape_id: Option<u32>,
        is_notes: bool,
        label: String,
    },
    Export(ExportDialogState),
    OpenPath,
    InsertPicturePath,
    InsertLinkUrl,
    SaveAs,
    Confirm(ConfirmSpec),
    Palette(PaletteState),
    Help,
    /// A structured form from [`super::dialogs`].
    Dialog(Box<DialogState>),
    /// The app theme list; its state is `StudioApp::theme_picker`.
    ThemePicker,
}

/// A table cell range: table shape id, anchor (row, column) and focus (row, column).
pub type TableSelection = (u32, (usize, usize), (usize, usize));

/// The state of a toggle across a selection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TriState {
    #[default]
    Off,
    On,
    Mixed,
}

impl TriState {
    /// `Off` for no values, `Mixed` when the values disagree.
    pub fn from_values(values: impl IntoIterator<Item = bool>) -> Self {
        let mut state = None;
        for v in values {
            let next = if v { Self::On } else { Self::Off };
            if state.is_some_and(|s| s != next) {
                return Self::Mixed;
            }
            state = Some(next);
        }
        state.unwrap_or_default()
    }

    pub fn is_on(self) -> bool {
        self == Self::On
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FormatPainterMode {
    #[default]
    Off,
    /// Apply once, then turn off.
    Single,
    /// Keep applying until Esc.
    Locked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindMatch {
    pub slide_id: u32,
    pub slide_index: usize,
    pub shape_id: Option<u32>,
    /// "shape", "notes", "table" or "comment".
    pub source_kind: String,
    /// UTF-8 byte offsets into the source's plain text.
    pub start_byte: usize,
    pub end_byte: usize,
    pub snippet: String,
}

#[derive(Debug, Clone, Default)]
pub struct FindReplaceState {
    pub open: bool,
    /// Keys go to the find bar until a click lands elsewhere.
    pub focused: bool,
    pub replace_open: bool,
    pub query: String,
    pub replace: String,
    pub focus_replace: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub matches: Vec<FindMatch>,
    pub current: usize,
}

impl FindReplaceState {
    /// Rows the find bar takes from the top of the canvas.
    pub fn rows(&self) -> u16 {
        match (self.open, self.replace_open) {
            (false, _) => 0,
            (true, false) => 1,
            (true, true) => 2,
        }
    }
}

/// Most recent first, without duplicates.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecentFiles {
    pub paths: Vec<PathBuf>,
}

impl RecentFiles {
    pub const LIMIT: usize = 10;

    pub fn push(&mut self, path: PathBuf) {
        self.paths.retain(|p| *p != path);
        self.paths.insert(0, path);
        self.paths.truncate(Self::LIMIT);
    }
}

#[derive(Debug, Clone)]
pub struct SlideshowState {
    pub slide_index: usize,
    pub blackout: bool,
    pub whiteout: bool,
    pub laser_on: bool,
    /// Normalized slide coordinates and age/alpha.
    pub laser_trail: Vec<([f32; 2], f32)>,
    pub presenter_hud: bool,
    pub started_at: Instant,
    pub jump_digits: String,
    pub overlay_dirty: bool,
    pub timer_paused: bool,
    /// Presenter time before `timer_resumed_at`.
    pub timer_accum_ms: u64,
    pub timer_resumed_at: Option<Instant>,
    pub notes_scroll: usize,
    pub grid_open: bool,
    pub grid_selected: usize,
    pub help_open: bool,
    pub ink_tool: DrawTool,
    /// Ink per slide id, dropped when the show ends.
    pub ink_strokes: BTreeMap<u32, Vec<InkAnnotStroke>>,
    /// Click groups shown so far; 0 is the slide before its first click.
    pub build_step: usize,
    pub anim_due: Option<Instant>,
    pub transition_kind: Option<String>,
    pub transition_dir: Option<String>,
    pub transition_started: Option<Instant>,
    pub transition_dur_ms: u32,
    pub slide_entered_at: Instant,
    pub advance_ms: Option<u32>,
    pub advance_on_click: bool,
    pub custom_show_slides: Option<Vec<u32>>,
    pub custom_show_name: Option<String>,
}

impl Default for SlideshowState {
    fn default() -> Self {
        Self {
            slide_index: 0,
            blackout: false,
            whiteout: false,
            laser_on: false,
            laser_trail: vec![],
            presenter_hud: false,
            started_at: Instant::now(),
            jump_digits: String::new(),
            overlay_dirty: true,
            timer_paused: false,
            timer_accum_ms: 0,
            timer_resumed_at: None,
            notes_scroll: 0,
            grid_open: false,
            grid_selected: 0,
            help_open: false,
            ink_tool: DrawTool::Select,
            ink_strokes: BTreeMap::new(),
            build_step: 0,
            anim_due: None,
            transition_kind: None,
            transition_dir: None,
            transition_started: None,
            transition_dur_ms: 0,
            slide_entered_at: Instant::now(),
            advance_ms: None,
            advance_on_click: true,
            custom_show_slides: None,
            custom_show_name: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct StudioUiState {
    pub dark: bool,
    pub ko: bool,
    pub active_tab: RibbonTabId,
    pub ribbon_collapsed: bool,
    pub ribbon_full: Option<bool>,
    pub filmstrip_open: bool,
    pub compact_filmstrip_open: bool,
    pub filmstrip_width: Option<u16>,
    pub filmstrip_scroll: usize,
    pub notes_open: bool,
    pub notes_scroll: usize,
    pub help_scroll: usize,
    pub notes_rows: u16,
    pub active_popover: Option<RibbonPopover>,
    pub popover_selected: usize,
    pub pan_pt: [f32; 2],
    pub table_cell: Option<(u32, usize, usize)>,
    pub zoom: f32,
    pub zoom_fit: bool,
    pub selected_slide_id: u32,
    pub selected_shape_id: Option<u32>,
    pub edit_mode: EditMode,
    pub slideshow: Option<SlideshowState>,
    pub drag_reorder: Option<DragDropState<u32, u32>>,
    pub notes_drag: Option<PaneDividerDrag>,
    pub hover: Option<StudioHit>,
    pub last_cell_px: (u16, u16),
    /// Hangul 2-beolsik input. Independent of the UI language in `ko`.
    pub ime_hangul: bool,
    pub focus_context: FocusContext,
    pub keytips_open: bool,
    /// First letter of a two-letter key tip typed so far.
    pub keytip_prefix: Option<char>,
    pub format_painter: FormatPainterMode,
    pub snap_enabled: bool,
    pub filmstrip_drag: Option<PaneDividerDrag>,
    pub drawer_drag: Option<PaneDividerDrag>,
    pub find: FindReplaceState,
    /// Table shape id with the anchor and focus cells (row, column).
    pub table_selection: Option<TableSelection>,
    /// Group shape entered by a double click.
    pub group_edit_id: Option<u32>,
    pub recent_colors: Vec<[u8; 3]>,
    pub font_filter: String,
    /// Columns of a grid popover. Zero or one means a plain list.
    pub popover_cols: usize,
    pub comment_author: String,
    pub comment_filter_unresolved: bool,
    pub comment_deck_wide: bool,
    pub editing_comment_id: Option<String>,
    pub files_dir: Option<PathBuf>,
    /// Name and whether the entry is a directory.
    pub files_entries: Vec<(String, bool)>,
    pub files_indexing: bool,
    pub format_focus: usize,
    pub format_editing: bool,
    pub format_draft: String,
    pub view_mode: ViewMode,
    /// The master or layout part the master view edits.
    pub master_part: Option<String>,
    pub master_scroll: usize,
    /// Extra slides selected in the filmstrip or the sorter.
    pub selected_slide_ids: BTreeSet<u32>,
    pub collapsed_sections: BTreeSet<String>,
    pub sorter_scroll: usize,
    pub show_rulers: bool,
    pub show_gridlines: bool,
    pub show_guides: bool,
    pub guides_h_pt: Vec<f32>,
    pub guides_v_pt: Vec<f32>,
    pub draw_tool: DrawTool,
    pub draw_color: [u8; 3],
    pub draw_width_pt: f32,
    /// The stroke being drawn, in slide points.
    pub draw_draft_pt: Vec<[f32; 2]>,
    pub selection_selected: usize,
    pub selection_scroll: usize,
    pub selection_expanded: BTreeSet<u32>,
    pub anim_selected: usize,
    pub anim_scroll: usize,
    pub transition_selected: usize,
    /// A built-in app theme id; `dark` follows it.
    pub theme_id: String,
    pub ruler_unit: RulerUnit,
    pub mouse_capture: bool,
}

impl Default for StudioUiState {
    fn default() -> Self {
        Self {
            dark: true,
            ko: false,
            active_tab: RibbonTabId::Home,
            ribbon_collapsed: false,
            ribbon_full: None,
            filmstrip_open: true,
            compact_filmstrip_open: false,
            filmstrip_width: None,
            filmstrip_scroll: 0,
            notes_open: true,
            notes_scroll: 0,
            help_scroll: 0,
            notes_rows: 5,
            active_popover: None,
            popover_selected: 0,
            pan_pt: [0.; 2],
            table_cell: None,
            zoom: 1.,
            zoom_fit: true,
            selected_slide_id: 0,
            selected_shape_id: None,
            edit_mode: EditMode::Normal,
            slideshow: None,
            drag_reorder: None,
            notes_drag: None,
            hover: None,
            last_cell_px: (10, 20),
            ime_hangul: false,
            focus_context: FocusContext::None,
            keytips_open: false,
            keytip_prefix: None,
            format_painter: FormatPainterMode::Off,
            snap_enabled: true,
            filmstrip_drag: None,
            drawer_drag: None,
            find: FindReplaceState::default(),
            table_selection: None,
            group_edit_id: None,
            recent_colors: vec![],
            font_filter: String::new(),
            popover_cols: 0,
            comment_author: String::new(),
            comment_filter_unresolved: false,
            comment_deck_wide: false,
            editing_comment_id: None,
            files_dir: None,
            files_entries: vec![],
            files_indexing: false,
            format_focus: 0,
            format_editing: false,
            format_draft: String::new(),
            view_mode: ViewMode::Normal,
            master_part: None,
            master_scroll: 0,
            selected_slide_ids: BTreeSet::new(),
            collapsed_sections: BTreeSet::new(),
            sorter_scroll: 0,
            show_rulers: false,
            show_gridlines: false,
            show_guides: false,
            guides_h_pt: vec![],
            guides_v_pt: vec![],
            draw_tool: DrawTool::Select,
            draw_color: [0xC0, 0x00, 0x00],
            draw_width_pt: 2.,
            draw_draft_pt: vec![],
            selection_selected: 0,
            selection_scroll: 0,
            selection_expanded: BTreeSet::new(),
            anim_selected: 0,
            anim_scroll: 0,
            transition_selected: 0,
            theme_id: "editorial-dark".into(),
            ruler_unit: RulerUnit::Cm,
            mouse_capture: true,
        }
    }
}

/// Both rectangles are [x, y, width, height] in absolute terminal pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SlideViewport {
    pub canvas_px: [f32; 4],
    pub slide_rect_px: [f32; 4],
    pub slide_w_pt: f32,
    pub slide_h_pt: f32,
    pub scale_px_per_pt: f32,
}

impl SlideViewport {
    /// Manual zoom is a multiplier of the centered fit scale.
    pub fn compute(
        canvas_rect: Rect,
        cell_px: (u16, u16),
        slide_w_pt: f32,
        slide_h_pt: f32,
        zoom: f32,
        zoom_fit: bool,
    ) -> Self {
        Self::fit(
            canvas_rect,
            cell_px,
            slide_w_pt,
            slide_h_pt,
            12.,
            if zoom_fit { 1. } else { zoom },
        )
    }

    pub fn fullscreen(area: Rect, cell_px: (u16, u16), w: f32, h: f32) -> Self {
        Self::fit(area, cell_px, w, h, 0., 1.)
    }

    fn fit(
        canvas_rect: Rect,
        cell_px: (u16, u16),
        slide_w_pt: f32,
        slide_h_pt: f32,
        padding: f32,
        zoom: f32,
    ) -> Self {
        let (cw, ch) = (cell_px.0 as f32, cell_px.1 as f32);
        let x = canvas_rect.x as f32 * cw;
        let y = canvas_rect.y as f32 * ch;
        let w = canvas_rect.width as f32 * cw;
        let h = canvas_rect.height as f32 * ch;
        let fit = if slide_w_pt > 0. && slide_h_pt > 0. {
            let inset = (2. * padding).min(w.min(h) * 0.5);
            ((w - inset) / slide_w_pt).min((h - inset) / slide_h_pt)
        } else {
            0.
        };
        let scale = fit * zoom;
        let (sw, sh) = (slide_w_pt * scale, slide_h_pt * scale);
        Self {
            canvas_px: [x, y, w, h],
            slide_rect_px: [x + (w - sw) / 2., y + (h - sh) / 2., sw, sh],
            slide_w_pt,
            slide_h_pt,
            scale_px_per_pt: scale,
        }
    }

    pub fn pt_to_px(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        let [ox, oy, ..] = self.slide_rect_px;
        [ox + x * self.scale_px_per_pt, oy + y * self.scale_px_per_pt]
    }

    pub fn px_to_pt(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        let [ox, oy, ..] = self.slide_rect_px;
        if self.scale_px_per_pt == 0. {
            return [0.; 2];
        }
        [
            (x - ox) / self.scale_px_per_pt,
            (y - oy) / self.scale_px_per_pt,
        ]
    }

    pub fn norm_to_px(&self, [u, v]: [f32; 2]) -> [f32; 2] {
        let [x, y, w, h] = self.slide_rect_px;
        [x + u * w, y + v * h]
    }

    pub fn px_to_norm(&self, [x, y]: [f32; 2]) -> Option<[f32; 2]> {
        let [ox, oy, w, h] = self.slide_rect_px;
        if w <= 0. || h <= 0. || !(ox..=ox + w).contains(&x) || !(oy..=oy + h).contains(&y) {
            return None;
        }
        Some([((x - ox) / w).min(1.), ((y - oy) / h).min(1.)])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StudioHit {
    Action(ActionId),
    RibbonTab(RibbonTabId),
    FilmstripSlide(u32),
    FilmstripToggle,
    NotesDivider,
    NotesArea,
    CanvasStage,
    CanvasShape(u32),
    StatusPlay,
    StatusZoomOut,
    StatusZoomIn,
    StatusZoomFit,
    StatusLang,
    StatusTheme,
    ModalItem(usize),
    ModalConfirm(bool),
    ModalBackdrop,
    ModalCard,
    ModalInput,
    RibbonOverflow,
    PopoverItem(usize),
    Placeholder(usize),
    TableCell(u32, usize, usize),
    ContextMenuItem(usize),
    NotesSave,
    StatusLayout,
    FormatField(usize),
    FilmstripDivider,
    RightDrawerDivider,
    StatusZoomSlider,
    DialogField(usize),
    /// Row and column of a dialog grid cell. Row 0 is the first data row.
    DialogGridCell(usize, usize),
    /// 0 = primary, 1 = cancel, 2 = secondary.
    DialogButton(usize),
    FindInput,
    ReplaceInput,
    FindPrev,
    FindNext,
    FindReplaceOne,
    FindReplaceAll,
    FindToggleCase,
    FindToggleWord,
    FindClose,
    MiniToolbarAction(ActionId),
    CanvasCommentPin(usize),
    CanvasScrollbarH,
    CanvasScrollbarV,
    StatusBadgeReload,
    PopoverSearchInput,
    PopoverTab(usize),
    TableGridCell(usize, usize),
    AuditQuickFix(usize),
    CommentEdit(usize),
    CommentFilterToggle,
    CommentScopeToggle,
    CommentAuthorEdit,
    FileBrowserEntry(usize),
    FileBrowserUp,
    FileRecent(usize),
    FormatToggle(usize),
    SorterSlide(u32),
    SorterSection(usize),
    SectionHeader(usize),
    SectionToggle(usize),
    MasterPart(usize),
    RulerH,
    RulerV,
    GuideLineH(usize),
    GuideLineV(usize),
    FocusExit,
    SelectionRow(usize),
    SelectionEye(u32),
    SelectionLock(u32),
    SelectionRename(u32),
    SelectionMoveUp(u32),
    SelectionMoveDown(u32),
    TransitionPreset(usize),
    TransitionField(usize),
    TransitionApplyAll,
    AnimationRow(usize),
    AnimationAdd,
    AnimationEdit(u32),
    AnimationDelete(u32),
    AnimationUp(u32),
    AnimationDown(u32),
    ThemePickerRow(usize),
    ThemePickerBackdrop,
    MediaPlay(u32),
    TextShapeHandle(u32, ResizeHandle),
    TextShapeRotate(u32),
    PresenterTimerToggle,
    PresenterTimerReset,
    PresenterGridCell(usize),
    StatusMouseCapture,
    StatusViewMode(ViewMode),
}

pub struct StudioFrameView<'a> {
    pub deck: &'a PptxDeck,
    pub deck_epoch: u64,
    pub deck_title: String,
    pub dirty: bool,
    pub ui: &'a StudioUiState,
    pub right_drawer: Option<&'a RightDrawerState>,
    pub manip: &'a DirectManipState,
    pub layout: StudioLayout,
    pub viewport: SlideViewport,
    pub editor: &'a Editor,
    pub draft: &'a str,
    pub palette: StudioPalette,
    pub styles: SemanticStyles,
    pub text_ui: bool,
    pub cell_px: (u16, u16),
    pub active_notes: String,
    pub active_slide_index: usize,
    pub active_layout_name: String,
    pub toast: Option<(String, ToastLevel)>,
    pub can_undo: bool,
    pub can_redo: bool,
    pub protocol: TerminalImageProtocol,
    pub preedit: Option<String>,
    pub scene: Option<&'a SlideScene>,
    pub read_only: bool,
    /// The file changed on disk since it was opened or saved. A badge only.
    pub external_changed: bool,
    pub is_signed: bool,
    pub is_protected: bool,
    pub has_macros: bool,
    pub undo_label: Option<&'a str>,
    pub redo_label: Option<&'a str>,
    pub recent_files: &'a [PathBuf],
    pub bold_state: TriState,
    pub italic_state: TriState,
    pub underline_state: TriState,
    pub(crate) session_id: u64,
    pub(crate) scene_gen: u64,
    pub(crate) media_epoch: u64,
    pub(crate) font_gen: u64,
    /// Epoch of every slide without its own entry in `slide_epochs`.
    pub(crate) slide_epoch_base: u64,
    pub(crate) slide_epochs: &'a BTreeMap<u32, u64>,
    pub(crate) active_shapes: Option<&'a [ShapeNode]>,
    pub(crate) active_comments: Option<&'a [CommentEntry]>,
    pub(crate) draw_inline_strip: bool,
    pub(crate) f6_locked: bool,
    pub active_animations: &'a [AnimationNode],
    pub active_hidden_shapes: &'a BTreeSet<u32>,
    /// The master or layout part and its shapes, in the master view only.
    pub master_scene: Option<&'a SlideScene>,
    pub master_shapes: Option<&'a [ShapeNode]>,
    pub theme_picker: Option<&'a ThemePickerState>,
    pub(crate) master_epoch: u64,
}

impl StudioFrameView<'_> {
    pub(crate) fn slide_epoch(&self, slide_id: u32) -> u64 {
        self.slide_epochs
            .get(&slide_id)
            .copied()
            .unwrap_or(self.slide_epoch_base)
    }

    pub(crate) fn master_part_hash(&self) -> u64 {
        hash_of(&self.ui.master_part)
    }

    pub(crate) fn hidden_hash(&self) -> u64 {
        hash_of(self.active_hidden_shapes)
    }

    pub(crate) fn build_step(&self) -> usize {
        self.ui.slideshow.as_ref().map_or(0, |s| s.build_step)
    }
}

/// A stable in-process hash for cache keys.
pub(super) fn hash_of(value: &impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

/// Screen slots a paint must redraw: bits 0..=6 follow the `SLOT_*` regions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct DirtySlots(u8);

impl DirtySlots {
    pub(super) const NONE: Self = Self(0);
    pub(super) const TOP: Self = Self(1 << 0);
    pub(super) const LEFT: Self = Self(1 << 1);
    pub(super) const CANVAS: Self = Self(1 << 2);
    pub(super) const NOTES: Self = Self(1 << 3);
    pub(super) const STATUS: Self = Self(1 << 4);
    pub(super) const RIGHT_DRAWER: Self = Self(1 << 5);
    pub(super) const FIND: Self = Self(1 << 6);
    pub(super) const OVERLAY: Self = Self(1 << 7);
    pub(super) const BASE: Self = Self(0x7F);
    pub(super) const ALL: Self = Self(0xFF);

    pub(super) fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub(super) fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub(super) fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    pub(super) fn from_slot(slot: usize) -> Self {
        Self(if slot <= 6 { 1 << slot } else { 0 })
    }
}

impl std::ops::BitOr for DirtySlots {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for DirtySlots {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// Inputs that force a full repaint when they change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PaintKey {
    pub(super) area: Rect,
    pub(super) cell: (u16, u16),
    pub(super) protocol: TerminalImageProtocol,
    pub(super) ko: bool,
    pub(super) dark: bool,
    pub(super) no_color: bool,
    pub(super) slideshow: bool,
    pub(super) layout: StudioLayout,
    pub(super) view_mode: ViewMode,
    pub(super) theme_hash: u64,
    pub(super) show_rulers: bool,
    pub(super) show_gridlines: bool,
    pub(super) show_guides: bool,
    pub(super) master_part_hash: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CanvasCacheKey {
    pub(super) session_id: u64,
    pub(super) deck_epoch: u64,
    pub(super) scene_gen: u64,
    pub(super) media_epoch: u64,
    pub(super) font_gen: u64,
    pub(super) slide_id: u32,
    pub(super) dst_bits: [u32; 4],
    pub(super) canvas_px: [u32; 2],
    pub(super) clip_px: [i32; 4],
    pub(super) view_mode: ViewMode,
    pub(super) master_part_hash: u64,
    pub(super) master_epoch: u64,
    pub(super) hidden_hash: u64,
    pub(super) build_step: usize,
}

#[derive(Default)]
pub(super) struct CanvasRasterCache {
    pub(super) key: Option<CanvasCacheKey>,
    pub(super) pixmap: Option<tiny_skia::Pixmap>,
}

impl CanvasRasterCache {
    pub(super) fn clear(&mut self) {
        self.key = None;
        self.pixmap = None;
    }
}

#[cfg(test)]
mod tests {
    use super::DirtySlots as D;

    #[test]
    fn dirty_slots_combine_and_map_slots() {
        let mut d = D::NONE;
        assert!(d.is_empty() && D::default() == D::NONE);
        d |= D::TOP;
        assert_eq!(d | D::NOTES, D::from_slot(0) | D::from_slot(3));
        assert!(d.contains(D::TOP) && !d.contains(D::TOP | D::LEFT));
        assert!(d.intersects(D::TOP | D::LEFT) && !d.intersects(D::OVERLAY));
        assert_eq!(D::from_slot(6), D::FIND);
        assert_eq!(D::from_slot(7), D::NONE);
        assert!(D::ALL.contains(D::BASE | D::OVERLAY) && !D::BASE.intersects(D::OVERLAY));
        let all = (0..7).fold(D::NONE, |d, s| d | D::from_slot(s));
        assert_eq!(all, D::BASE);
    }
}

#[test]
fn slide_projection_round_trips() {
    let close = |a: [f32; 2], b: [f32; 2]| {
        assert!(
            (a[0] - b[0]).abs() < 0.001 && (a[1] - b[1]).abs() < 0.001,
            "{a:?} != {b:?}"
        );
    };
    for (w, h) in [(960., 540.), (720., 540.)] {
        for fit in [true, false] {
            let vp = SlideViewport::compute(Rect::new(5, 3, 100, 32), (10, 20), w, h, 1.25, fit);
            close(vp.norm_to_px([0.5, 0.5]), [550., 380.]);
            let [x, y, sw, sh] = vp.slide_rect_px;
            close(
                [sw / sh, vp.scale_px_per_pt],
                [
                    w / h,
                    (976_f32 / w).min(616. / h) * if fit { 1. } else { 1.25 },
                ],
            );
            assert!(vp.px_to_norm([x - 1., y]).is_none());
            for uv in [[0., 0.], [0.26, 0.75], [1., 1.]] {
                let pt = [uv[0] * w, uv[1] * h];
                let px = vp.norm_to_px(uv);
                close(vp.pt_to_px(pt), px);
                close(vp.px_to_pt(px), pt);
                close(vp.px_to_norm(px).unwrap(), uv);
            }
        }
    }
    let area = Rect::new(0, 0, 96, 27);
    assert_eq!(
        SlideViewport::fullscreen(area, (10, 20), 960., 540.).slide_rect_px,
        [0., 0., 960., 540.]
    );
    assert_eq!(
        SlideViewport::compute(area, (10, 20), 960., 540., 1., true).slide_rect_px[1],
        12.
    );
    let empty = SlideViewport::compute(Rect::ZERO, (10, 20), 960., 540., 1., true);
    assert_eq!(empty.px_to_norm([0., 0.]), None);
}
