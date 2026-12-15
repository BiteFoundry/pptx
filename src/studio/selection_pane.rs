//! The Selection pane, the slide sorter and slide master views, and slide
//! sections. Stage 3B-1 fills in these hooks.
use super::{
    dialogs::DialogState, filmstrip::ThumbnailCache, input::InputOutcome, ActionId, StudioApp,
    StudioFrameView, StudioHit,
};
use crate::render::MediaCache;
use anyhow::Result;
use bitefoundry_pixel_ui::DrawCtx;
use bitefoundry_tui_mouse::HitMap;
use ratatui::{crossterm::event::KeyEvent, layout::Rect, Frame};

pub fn paint_drawer(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    let _ = hits;
    ctx.surf.clear(view.palette.chrome_drawer);
}

/// The text view of the Selection pane.
pub fn render_text(
    frame: &mut Frame<'_>,
    area: Rect,
    view: &StudioFrameView<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    let _ = (frame, area, view, hits);
}

/// Keys while the Selection pane has focus.
pub fn handle_key(app: &mut StudioApp, key: KeyEvent) -> InputOutcome {
    let _ = (app, key);
    InputOutcome::Ignored
}

/// Selection*, Sorter*, Section* and MasterPart hits.
pub fn handle_hit(app: &mut StudioApp, hit: StudioHit) -> InputOutcome {
    let _ = (app, hit);
    InputOutcome::Ignored
}

/// Section and slide master commands; false when not handled.
pub fn handle_action(app: &mut StudioApp, action: ActionId) -> Result<bool> {
    let _ = (app, action);
    Ok(false)
}

/// SectionAdd, SectionRename, ShapeRename and MasterRename dialogs.
pub fn submit_dialog(app: &mut StudioApp, state: &DialogState) -> Result<()> {
    let _ = (app, state);
    Ok(())
}

/// The canvas of the slide sorter and slide master views. True when
/// thumbnails over `budget` wait for another frame.
pub(super) fn paint_view_canvas(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    thumbs: &mut ThumbnailCache,
    media: &mut MediaCache,
    hits: &mut HitMap<StudioHit>,
    budget: Option<usize>,
) -> bool {
    let _ = (thumbs, media, hits, budget);
    ctx.surf.clear(view.palette.desk_bg);
    false
}
