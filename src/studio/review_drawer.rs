use super::{
    audit_drawer,
    chrome::{rows, Chrome},
    input::InputOutcome,
    ActionId, DrawerKind, EditMode, StudioApp, StudioFrameView, StudioHit,
};
use bitefoundry_pixel_ui::{DrawCtx, UiFontRole};
use bitefoundry_tui_mouse::HitMap;
use ratatui::{
    crossterm::event::{Event, KeyCode},
    layout::Rect,
};

pub fn handle_event(app: &mut StudioApp, event: &Event) -> Option<InputOutcome> {
    if app.right_drawer.is_some()
        && matches!(app.ui.edit_mode, EditMode::Normal)
        && matches!(event,Event::Key(k) if k.code==KeyCode::Esc)
    {
        app.right_drawer = None;
        return Some(InputOutcome::Base);
    }
    None
}

pub fn action(kind: DrawerKind) -> ActionId {
    match kind {
        DrawerKind::Files => ActionId::ToggleFilesDrawer,
        DrawerKind::Review => ActionId::ToggleReviewDrawer,
        DrawerKind::Audit => ActionId::ToggleAuditDrawer,
    }
}

pub fn paint(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
    mut area: Rect,
) {
    let Some(drawer) = view.right_drawer else {
        return;
    };
    let toggle = action(drawer.kind);
    ctx.surf.clear(view.palette.chrome_drawer);
    let mut bar = Chrome::new(view, area, ctx, hits);
    bar.register(area, StudioHit::Action(toggle));
    bar.center(
        rows(&mut area, 1),
        toggle.label(view.ui.ko),
        view.palette.ink,
        UiFontRole::Primary,
    );
    if drawer.kind == DrawerKind::Audit {
        audit_drawer::paint(view, &mut bar, area);
    }
}
