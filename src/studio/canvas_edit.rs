use super::{input::InputOutcome, ActionId, StudioApp};
use ratatui::crossterm::event::Event;

pub use super::chrome::paint_canvas_stage;

pub fn handle_event(_app: &mut StudioApp, _event: &Event) -> Option<InputOutcome> {
    None
}

pub fn perform_action(_app: &mut StudioApp, _action: ActionId) -> anyhow::Result<()> {
    anyhow::bail!("pending Wave 3 implementation")
}
