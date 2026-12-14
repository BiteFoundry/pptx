use super::{input::InputOutcome, StudioApp, StudioFrameView, StudioHit};
use bitefoundry_pixel_ui::DrawCtx;
use bitefoundry_tui_mouse::HitMap;
use ratatui::{crossterm::event::Event, layout::Rect, Frame};

pub(super) fn handle_event(_app: &mut StudioApp, _ev: &Event) -> Option<InputOutcome> {
    None
}

pub(super) fn paint_pixel(
    _view: &StudioFrameView<'_>,
    _ctx: &mut DrawCtx<'_>,
    _hits: &mut HitMap<StudioHit>,
) {
}

pub(super) fn render_text(
    _frame: &mut Frame<'_>,
    _area: Rect,
    _view: &StudioFrameView<'_>,
    _hits: &mut HitMap<StudioHit>,
) {
}
