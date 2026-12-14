use super::{
    actions::{ActionId, RibbonTabId},
    layout::StudioLayout,
};
use bitefoundry_pixel_ui::StudioPalette;
use bitefoundry_pptx::PptxDeck;
use bitefoundry_theme::SemanticStyles;
use bitefoundry_tui_chrome::{ConfirmSpec, Editor, PaletteState};
use bitefoundry_tui_mouse::{DragDropState, PaneDividerDrag};
use ratatui::layout::Rect;
use std::time::Instant;

#[derive(Debug, Clone, Default)]
pub enum EditMode {
    #[default]
    Normal,
    InlineText {
        shape_id: Option<u32>,
        is_notes: bool,
        label: String,
    },
    OpenPath,
    SaveAs,
    Confirm(ConfirmSpec),
    Palette(PaletteState),
    Help,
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
    pub filmstrip_width: Option<u16>,
    pub filmstrip_scroll: usize,
    pub notes_open: bool,
    pub notes_rows: u16,
    pub notes_focused: bool,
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
            filmstrip_width: None,
            filmstrip_scroll: 0,
            notes_open: true,
            notes_rows: 5,
            notes_focused: false,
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
        let (cw, ch) = (cell_px.0 as f32, cell_px.1 as f32);
        let x = canvas_rect.x as f32 * cw;
        let y = canvas_rect.y as f32 * ch;
        let w = canvas_rect.width as f32 * cw;
        let h = canvas_rect.height as f32 * ch;
        let fit = if slide_w_pt > 0. && slide_h_pt > 0. {
            (w / slide_w_pt).min(h / slide_h_pt)
        } else {
            0.
        };
        let scale = if zoom_fit { fit } else { fit * zoom };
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
}

pub struct StudioFrameView<'a> {
    pub deck: &'a PptxDeck,
    pub deck_epoch: u64,
    pub deck_title: String,
    pub dirty: bool,
    pub ui: &'a StudioUiState,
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
                    (1000_f32 / w).min(640. / h) * if fit { 1. } else { 1.25 },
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
    let empty = SlideViewport::compute(Rect::ZERO, (10, 20), 960., 540., 1., true);
    assert_eq!(empty.px_to_norm([0., 0.]), None);
}
