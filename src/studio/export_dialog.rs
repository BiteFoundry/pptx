use super::{
    chrome::Chrome, input::InputOutcome, ActionId, EditMode, ExportDialogState, StudioApp,
    StudioFrameView, StudioHit,
};
use bitefoundry_pixel_ui::{DrawCtx, UiFontRole};
use bitefoundry_tui_chrome::centered_modal_rect;
use bitefoundry_tui_mouse::HitMap;
use ratatui::crossterm::event::{KeyCode, KeyEvent};

const FORMATS: [ActionId; 4] = [
    ActionId::ExportPdf,
    ActionId::ExportPng,
    ActionId::ExportMarkdown,
    ActionId::PrintDeck,
];

pub fn open(app: &mut StudioApp, action: ActionId) {
    let format_idx = FORMATS.iter().position(|&id| id == action).unwrap();
    app.begin_input(
        EditMode::Export(ExportDialogState {
            format_idx,
            ..Default::default()
        }),
        String::new(),
    );
}

pub fn title(state: &ExportDialogState, ko: bool) -> &'static str {
    FORMATS[state.format_idx].label(ko)
}

pub fn key(app: &mut StudioApp, key: KeyEvent) -> InputOutcome {
    if key.code == KeyCode::Esc {
        app.cancel_inline_edit();
        InputOutcome::Base
    } else {
        InputOutcome::Ignored
    }
}

pub fn paint(
    view: &StudioFrameView<'_>,
    state: &ExportDialogState,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) -> Option<(u16, u16)> {
    let area = view.layout.top.union(view.layout.status);
    let mut bar = Chrome::new(view, area, ctx, hits);
    bar.register(area, StudioHit::ModalBackdrop);
    let card = centered_modal_rect(area, 40, 3);
    bar.ctx
        .surf
        .fill_rounded_rect(bar.px(card), 8., view.palette.surface_elevated);
    bar.center(
        card,
        title(state, view.ui.ko),
        view.palette.ink,
        UiFontRole::Primary,
    );
    None
}
