//! App themes and preferences kept between sessions, and the hooks that fill
//! the Transitions and Animations drawers, the theme picker, deck merge, split
//! and compare, theme variants, media playback and custom shows.
use super::{
    dialogs::{DialogKind, DialogState},
    geom::RulerUnit,
    input::InputOutcome,
    ActionId, EditMode, StudioApp, StudioFrameView, StudioHit, StudioUiState,
};
use anyhow::Result;
use bitefoundry_pixel_ui::DrawCtx;
use bitefoundry_tui_mouse::HitMap;
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, MouseEvent},
    layout::Rect,
    Frame,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Settings kept between sessions. Missing keys take their defaults.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Preferences {
    pub theme_id: String,
    pub ko: bool,
    pub ruler_unit: RulerUnit,
    pub snap_enabled: bool,
    pub show_rulers: bool,
    pub show_gridlines: bool,
    pub show_guides: bool,
    pub comment_author: String,
    pub mouse_capture: bool,
    pub default_zoom_fit: bool,
    pub default_zoom: f32,
}

impl Default for Preferences {
    fn default() -> Self {
        from_ui(&StudioUiState::default())
    }
}

fn from_ui(ui: &StudioUiState) -> Preferences {
    Preferences {
        theme_id: ui.theme_id.clone(),
        ko: ui.ko,
        ruler_unit: ui.ruler_unit,
        snap_enabled: ui.snap_enabled,
        show_rulers: ui.show_rulers,
        show_gridlines: ui.show_gridlines,
        show_guides: ui.show_guides,
        comment_author: ui.comment_author.clone(),
        mouse_capture: ui.mouse_capture,
        default_zoom_fit: ui.zoom_fit,
        default_zoom: ui.zoom,
    }
}

/// Next to the file index, so `PPTX_DATA_DIR` moves both.
pub fn prefs_path() -> PathBuf {
    crate::index::default_db_path().with_file_name("studio-preferences.json")
}

/// The saved preferences, or the defaults when the file is missing or unreadable.
pub fn load() -> Preferences {
    std::fs::read(prefs_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Write `prefs`, unless the session is read-only.
pub fn save(prefs: &Preferences, read_only: bool) -> Result<()> {
    if read_only {
        return Ok(());
    }
    let path = prefs_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, serde_json::to_vec_pretty(prefs)?)?;
    Ok(())
}

/// An unknown theme keeps the current one.
pub fn apply_to_app(app: &mut StudioApp, prefs: &Preferences) {
    app.set_app_theme(&prefs.theme_id);
    let ui = &mut app.ui;
    ui.ko = prefs.ko;
    ui.ruler_unit = prefs.ruler_unit;
    ui.snap_enabled = prefs.snap_enabled;
    ui.show_rulers = prefs.show_rulers;
    ui.show_gridlines = prefs.show_gridlines;
    ui.show_guides = prefs.show_guides;
    ui.comment_author.clone_from(&prefs.comment_author);
    ui.mouse_capture = prefs.mouse_capture;
    ui.zoom_fit = prefs.default_zoom_fit;
    if prefs.default_zoom.is_finite() {
        ui.zoom = prefs.default_zoom.clamp(0.1, 10.);
    }
}

pub fn from_app(app: &StudioApp) -> Preferences {
    from_ui(&app.ui)
}

// Stage 3B-1 fills in the hooks below.

/// The text view of the Transitions and Animations drawers.
pub fn render_text_drawer(
    frame: &mut Frame<'_>,
    area: Rect,
    view: &StudioFrameView<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    let _ = (frame, area, view, hits);
}

pub fn paint_transitions_drawer(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    let _ = hits;
    ctx.surf.clear(view.palette.chrome_drawer);
}

pub fn paint_animations_drawer(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    let _ = hits;
    ctx.surf.clear(view.palette.chrome_drawer);
}

/// The theme picker over `area`, the whole terminal; returns the caret cell.
pub fn paint_theme_picker_pixel(
    view: &StudioFrameView<'_>,
    area: Rect,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) -> Option<(u16, u16)> {
    let _ = (view, ctx);
    hits.push(area, StudioHit::ThemePickerBackdrop);
    None
}

/// Esc closes the picker until its list lands.
pub fn handle_theme_picker_key(app: &mut StudioApp, key: KeyEvent) -> InputOutcome {
    if key.code != KeyCode::Esc {
        return InputOutcome::Ignored;
    }
    close_theme_picker(app);
    InputOutcome::Base
}

pub fn handle_theme_picker_mouse(
    app: &mut StudioApp,
    mouse: MouseEvent,
    area: Rect,
) -> InputOutcome {
    let _ = (app, mouse, area);
    InputOutcome::Ignored
}

fn close_theme_picker(app: &mut StudioApp) {
    app.theme_picker = None;
    app.ui.edit_mode = EditMode::Normal;
}

/// Transition*, Animation*, ThemePicker* and MediaPlay hits.
pub fn handle_hit(app: &mut StudioApp, hit: StudioHit) -> InputOutcome {
    let _ = (app, hit);
    InputOutcome::Ignored
}

pub fn open_dialog(app: &mut StudioApp, kind: DialogKind) {
    let _ = (app, kind);
}

/// MergeDeck, DiffDeck, SplitDeck, Preferences, ThemeVariant, AnimationEdit
/// and CustomShows dialogs.
pub fn submit_dialog(app: &mut StudioApp, state: &DialogState) -> Result<()> {
    let _ = (app, state);
    Ok(())
}

/// Draw, transition, animation, deck, theme variant, media, custom show,
/// theme picker and preferences commands; false when not handled.
pub fn handle_action(app: &mut StudioApp, action: ActionId) -> Result<bool> {
    let _ = (app, action);
    Ok(false)
}

pub fn play_media_shape(app: &mut StudioApp, shape_id: u32) -> Result<()> {
    let _ = (app, shape_id);
    Ok(())
}

/// Remove media extracted for playback.
pub fn cleanup_temp_media(app: &mut StudioApp) {
    app.temp_media_dir.take();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_round_trip_and_read_only_never_writes() -> Result<()> {
        if std::env::var_os("PPTX_PREFS_CHILD").is_none() {
            let dir = tempfile::tempdir()?;
            let status = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "studio::theme_prefs::tests::preferences_round_trip_and_read_only_never_writes",
                    "--nocapture",
                ])
                .env("PPTX_PREFS_CHILD", "1")
                .env("PPTX_DATA_DIR", dir.path())
                .status()?;
            assert!(status.success());
            return Ok(());
        }
        assert_eq!(load(), Preferences::default());
        let prefs = Preferences {
            theme_id: "editorial-light".into(),
            ko: true,
            ruler_unit: RulerUnit::Inch,
            show_guides: true,
            comment_author: "Reviewer".into(),
            mouse_capture: false,
            default_zoom_fit: false,
            default_zoom: 1.5,
            ..Default::default()
        };
        save(&prefs, true)?;
        assert!(!prefs_path().exists());
        save(&prefs, false)?;
        assert_eq!(load(), prefs);
        let mut app = StudioApp::blank(false, true)?;
        apply_to_app(&mut app, &prefs);
        assert!(!app.ui.dark && app.ui.ko && !app.ui.mouse_capture);
        assert_eq!(from_app(&app), prefs);
        // A corrupt file reads as the defaults and stays as it is.
        std::fs::write(prefs_path(), "{")?;
        assert_eq!(load(), Preferences::default());
        assert_eq!(std::fs::read_to_string(prefs_path())?, "{");
        Ok(())
    }
}
