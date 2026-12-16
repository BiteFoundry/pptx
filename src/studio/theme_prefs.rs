//! App themes and preferences kept between sessions, the Transitions and
//! Animations drawers, the theme picker, deck merge, split and compare, theme
//! variants, media playback and custom shows.
use super::{
    canvas_edit,
    chrome::{columns, rows as chrome_rows, trailing, Chrome},
    dialogs::{parse_hex, DialogField, DialogKind, DialogState},
    geom::{DrawTool, RulerUnit},
    input::InputOutcome,
    popovers,
    text_ui::paint_row,
    ActionId, DrawerKind, EditMode, StudioApp, StudioFrameView, StudioHit, StudioLayout,
    StudioUiState,
};
use anyhow::{bail, ensure, Context, Result};
use bitefoundry_pixel_ui::{DrawCtx, UiFontRole};
use bitefoundry_pptx::{
    AnimationClass, AnimationNode, AnimationTrigger, ColorSpec, CustomShowSpec, DiffKind,
    EditOptions, PptxDeck, PptxEdit, ShapeKind, ShapeNode, TransitionSpec,
};
use bitefoundry_runtime::sanitize_terminal_inline as inline;
use bitefoundry_theme::{builtin_entries, ThemeCatalog, ThemePickerOutcome, ThemePickerState};
use bitefoundry_tui_chrome::{fill_surface, truncate_width};
use bitefoundry_tui_mouse::HitMap;
use ratatui::{
    crossterm::event::{
        Event, KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind,
    },
    layout::{Margin, Rect},
    style::{Color, Modifier},
    Frame,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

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
    crate::export::pdf_png::write_atomic(&path, &serde_json::to_vec_pretty(prefs)?, true)?;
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

fn tr(ko: bool, en: &'static str, kr: &'static str) -> &'static str {
    if ko {
        kr
    } else {
        en
    }
}

/// The value after (or before) current in list, wrapping; an unknown value
/// starts from either end.
fn step<T: PartialEq + Clone>(list: &[T], current: &T, delta: isize) -> T {
    let n = list.len() as isize;
    let at = list
        .iter()
        .position(|v| v == current)
        .map_or(if delta > 0 { -1 } else { 0 }, |i| i as isize);
    list[(at + delta).rem_euclid(n) as usize].clone()
}

// Draw tools.

const INK: [[u8; 3]; 6] = [
    [220, 38, 38],
    [37, 99, 235],
    [22, 163, 74],
    [234, 179, 8],
    [15, 23, 42],
    [255, 255, 255],
];

// Transitions.

/// The ribbon presets first, then every other effect the writer knows.
pub const TRANSITION_KINDS: &[&str] = &[
    "none",
    "fade",
    "push",
    "wipe",
    "morph",
    "split",
    "cut",
    "cover",
    "pull",
    "strips",
    "wheel",
    "wedge",
    "zoom",
    "blinds",
    "checker",
    "circle",
    "comb",
    "diamond",
    "dissolve",
    "newsflash",
    "plus",
    "random",
    "randomBar",
    "cube",
    "box",
    "rotate",
    "orbit",
    "vortex",
    "switch",
    "flip",
    "ripple",
    "honeycomb",
    "doors",
    "window",
    "ferris",
    "gallery",
    "conveyor",
    "pan",
    "glitter",
    "warp",
    "flythrough",
    "flash",
    "shred",
    "reveal",
    "wheelReverse",
    "fallOver",
    "drape",
    "curtains",
    "wind",
    "prestige",
    "fracture",
    "crush",
    "peelOff",
    "pageCurlDouble",
    "pageCurlSingle",
    "airplane",
    "origami",
];
const DURATIONS: [u32; 6] = [250, 500, 750, 1000, 1500, 2000];
const DIRECTIONS: [Option<&str>; 5] = [None, Some("l"), Some("r"), Some("u"), Some("d")];
const MORPHS: [&str; 3] = ["byObject", "byWord", "byChar"];
const AFTER: [Option<u32>; 6] = [
    None,
    Some(2000),
    Some(5000),
    Some(10000),
    Some(15000),
    Some(30000),
];

fn kind_label(kind: &str, ko: bool) -> String {
    let quick = match kind {
        "none" => Some(ActionId::TransitionNone),
        "fade" => Some(ActionId::TransitionFade),
        "push" => Some(ActionId::TransitionPush),
        "wipe" => Some(ActionId::TransitionWipe),
        "morph" => Some(ActionId::TransitionMorph),
        _ => None,
    };
    if let Some(action) = quick {
        return action.label(ko).into();
    }
    // camelCase to words: "pageCurlDouble" reads "Page curl double".
    let mut out = String::new();
    for (i, c) in kind.chars().enumerate() {
        if i == 0 {
            out.extend(c.to_uppercase());
        } else if c.is_ascii_uppercase() {
            out.push(' ');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

fn direction_label(dir: Option<&str>, ko: bool) -> &'static str {
    match dir {
        Some("l") => tr(ko, "Left", "왼쪽"),
        Some("r") => tr(ko, "Right", "오른쪽"),
        Some("u") => tr(ko, "Up", "위"),
        Some("d") => tr(ko, "Down", "아래"),
        Some(_) => tr(ko, "Other", "기타"),
        None => tr(ko, "Default", "기본"),
    }
}

fn morph_label(option: Option<&str>, ko: bool) -> &'static str {
    match option {
        Some("byWord") => tr(ko, "Words", "단어"),
        Some("byChar") => tr(ko, "Characters", "문자"),
        _ => tr(ko, "Objects", "개체"),
    }
}

fn on_off(on: bool, ko: bool) -> &'static str {
    match on {
        true => tr(ko, "On", "켬"),
        false => tr(ko, "Off", "끔"),
    }
}

fn slide_transition(app: &StudioApp) -> Result<(u32, Option<TransitionSpec>)> {
    let slide_id = app.current_slide_id().context("No slide selected")?;
    Ok((slide_id, app.session.deck().slide_transition(slide_id)?))
}

/// kind with the old timing and advance settings; "none" without them
/// removes the transition.
fn with_kind(old: Option<TransitionSpec>, kind: &str) -> Option<TransitionSpec> {
    let old = old.unwrap_or_default();
    let direction = old.direction.clone().filter(|_| old.kind == kind);
    let morph_option = (kind == "morph")
        .then(|| old.morph_option.clone())
        .map(|m| m.unwrap_or_else(|| MORPHS[0].into()));
    let spec = TransitionSpec {
        kind: kind.into(),
        direction,
        morph_option,
        duration_ms: old.duration_ms.or(Some(500)),
        ..old
    };
    let plain = spec.advance_ms.is_none() && spec.advance_on_click != Some(false);
    (kind != "none" || !plain).then_some(spec)
}

fn set_transition(
    app: &mut StudioApp,
    slide_id: u32,
    transition: Option<TransitionSpec>,
) -> Result<()> {
    let label = tr(app.ui.ko, "Transition", "전환");
    let edit = PptxEdit::SetTransition {
        slide_id,
        transition,
    };
    app.apply_labeled_edits(&[edit], Some(label), None)?;
    Ok(())
}

fn apply_preset(app: &mut StudioApp, kind: &str) -> Result<()> {
    let (slide_id, old) = slide_transition(app)?;
    set_transition(app, slide_id, with_kind(old, kind))
}

/// Step drawer field i: duration, direction, morph unit, advance on click
/// and advance after.
fn change_field(app: &mut StudioApp, field: usize, delta: isize) -> Result<()> {
    let (slide_id, old) = slide_transition(app)?;
    let mut t = old.unwrap_or_else(|| TransitionSpec {
        kind: "none".into(),
        ..Default::default()
    });
    match field {
        0 => t.duration_ms = Some(step(&DURATIONS, &t.duration_ms.unwrap_or(500), delta)),
        1 => t.direction = step(&DIRECTIONS, &t.direction.as_deref(), delta).map(str::to_owned),
        2 if t.kind == "morph" => {
            let current = t.morph_option.as_deref().unwrap_or(MORPHS[0]);
            t.morph_option = Some(step(&MORPHS, &current, delta).into());
        }
        3 => t.advance_on_click = Some(!t.advance_on_click.unwrap_or(true)),
        4 => t.advance_ms = step(&AFTER, &t.advance_ms, delta),
        _ => return Ok(()),
    }
    set_transition(app, slide_id, Some(t))
}

/// The current slide's transition on every slide, as one undo step.
fn apply_to_all(app: &mut StudioApp) -> Result<()> {
    let (_, transition) = slide_transition(app)?;
    let edits: Vec<_> = app
        .session
        .deck()
        .slides()
        .iter()
        .map(|s| PptxEdit::SetTransition {
            slide_id: s.slide_id,
            transition: transition.clone(),
        })
        .collect();
    let label = ActionId::TransitionApplyAll.label(app.ui.ko);
    if app.apply_labeled_edits(&edits, Some(label), None)? {
        let ko = app.ui.ko;
        app.toasts.success(if ko {
            format!("슬라이드 {}개에 전환 적용", edits.len())
        } else {
            format!("Transition applied to {} slides", edits.len())
        });
    }
    Ok(())
}

// Drawer rows shared by the pixel and text views.

/// One cell of a drawer row; width 0 shares the space the fixed cells leave.
struct Cell {
    label: String,
    hit: Option<StudioHit>,
    on: bool,
    width: u16,
}

fn cell(label: impl Into<String>, hit: Option<StudioHit>, on: bool) -> Cell {
    Cell {
        label: label.into(),
        hit,
        on,
        width: 0,
    }
}

fn fixed(label: &str, hit: StudioHit, width: u16) -> Cell {
    Cell {
        width,
        ..cell(label, Some(hit), false)
    }
}

fn drawer_area(layout: &StudioLayout) -> Rect {
    layout.right_drawer_overlay.unwrap_or(layout.right_drawer)
}

/// Every visible cell with its row number and rect. The title row stays put
/// and the rest scroll.
fn place(area: Rect, rows: &[Vec<Cell>], scroll: usize) -> Vec<(usize, Rect, &Cell)> {
    let mut body = area.inner(Margin::new(1, 0));
    let mut out = vec![];
    let visible = rows
        .iter()
        .enumerate()
        .take(1)
        .chain(rows.iter().enumerate().skip(1 + scroll));
    for (n, row) in visible {
        if body.height == 0 {
            break;
        }
        let mut line = chrome_rows(&mut body, 1);
        let fixed: u16 = row.iter().map(|c| c.width).sum();
        let flex = row.iter().filter(|c| c.width == 0).count().max(1) as u16;
        let share = line.width.saturating_sub(fixed) / flex;
        for (k, c) in row.iter().enumerate() {
            let w = match (k + 1 == row.len(), c.width) {
                (true, _) => line.width,
                (false, 0) => share,
                (false, w) => w,
            };
            out.push((n, columns(&mut line, w), c));
        }
    }
    out
}

/// The cells the keyboard walks, in reading order, without the title.
fn focusable(rows: &[Vec<Cell>]) -> Vec<StudioHit> {
    rows.iter()
        .skip(1)
        .flatten()
        .filter_map(|c| c.hit)
        .collect()
}

fn transition_rows(view: &StudioFrameView<'_>) -> Vec<Vec<Cell>> {
    use StudioHit::*;
    let ko = view.ui.ko;
    let toggle = ActionId::ToggleTransitionsDrawer;
    let mut rows = vec![vec![cell(toggle.label(ko), Some(Action(toggle)), false)]];
    let slide = view.deck.slides().get(view.active_slide_index);
    // Only while the drawer is open: the painters run for an open drawer only.
    let spec = slide.and_then(|s| view.deck.slide_transition(s.slide_id).ok().flatten());
    let t = spec.unwrap_or_default();
    let kind = if t.kind.is_empty() {
        "none"
    } else {
        t.kind.as_str()
    };
    rows.push(vec![cell(
        format!(
            "{} {} · {}",
            tr(ko, "Slide", "슬라이드"),
            view.active_slide_index + 1,
            kind_label(kind, ko)
        ),
        None,
        false,
    )]);
    let after = t.advance_ms.map_or_else(
        || on_off(false, ko).to_owned(),
        |ms| format!("{} s", ms / 1000),
    );
    let mut fields = vec![
        format!(
            "{} {} ms",
            tr(ko, "Duration", "기간"),
            t.duration_ms.unwrap_or(500)
        ),
        format!(
            "{} {}",
            tr(ko, "Direction", "방향"),
            direction_label(t.direction.as_deref(), ko)
        ),
        format!(
            "{} {}",
            tr(ko, "Morph by", "모핑 단위"),
            morph_label(t.morph_option.as_deref(), ko)
        ),
        format!(
            "{} {}",
            tr(ko, "Advance on click", "클릭할 때"),
            on_off(t.advance_on_click.unwrap_or(true), ko)
        ),
        format!("{} {after}", tr(ko, "Advance after", "다음 시간 후")),
    ]
    .into_iter()
    .enumerate()
    .collect::<Vec<_>>();
    if kind != "morph" {
        fields.remove(2);
    }
    for (i, label) in fields {
        rows.push(vec![cell(label, Some(TransitionField(i)), false)]);
    }
    rows.push(vec![cell(
        ActionId::TransitionApplyAll.label(ko),
        Some(TransitionApplyAll),
        false,
    )]);
    rows.push(vec![cell(tr(ko, "Effects", "효과"), None, false)]);
    for (n, chunk) in TRANSITION_KINDS.chunks(3).enumerate() {
        let mut row: Vec<_> = chunk
            .iter()
            .enumerate()
            .map(|(k, name)| {
                let hit = TransitionPreset(n * 3 + k);
                cell(kind_label(name, ko), Some(hit), *name == kind)
            })
            .collect();
        while row.len() < 3 {
            row.push(cell("", None, false));
        }
        rows.push(row);
    }
    rows
}

fn badge(class: AnimationClass, ko: bool) -> &'static str {
    match class {
        AnimationClass::Entrance => tr(ko, "In", "나타내기"),
        AnimationClass::Emphasis => tr(ko, "Emph", "강조"),
        AnimationClass::Exit => tr(ko, "Out", "끝내기"),
        AnimationClass::MotionPath => tr(ko, "Path", "경로"),
    }
}

fn trigger_label(trigger: AnimationTrigger, ko: bool) -> &'static str {
    match trigger {
        AnimationTrigger::OnClick => tr(ko, "Click", "클릭"),
        AnimationTrigger::WithPrev => tr(ko, "With", "이전과 함께"),
        AnimationTrigger::AfterPrev => tr(ko, "After", "이전 다음"),
    }
}

fn shape_name(shapes: Option<&[ShapeNode]>, id: u32) -> String {
    shapes
        .and_then(|s| canvas_edit::find_shape(s, id))
        .map_or_else(|| format!("#{id}"), |s| s.name.clone())
}

/// Two lines an animation: order, kind and shape; then trigger, timing and
/// the row buttons.
fn animation_rows(view: &StudioFrameView<'_>) -> Vec<Vec<Cell>> {
    use StudioHit::*;
    let ko = view.ui.ko;
    let toggle = ActionId::ToggleAnimationsDrawer;
    let mut rows = vec![
        vec![cell(toggle.label(ko), Some(Action(toggle)), false)],
        vec![cell(
            format!("+ {}", ActionId::AddAnimation.label(ko)),
            Some(AnimationAdd),
            false,
        )],
    ];
    if view.active_animations.is_empty() {
        rows.push(vec![cell(
            tr(
                ko,
                "No animations. Select a shape, then add one.",
                "애니메이션이 없습니다. 도형을 선택한 뒤 추가하세요.",
            ),
            None,
            false,
        )]);
    }
    for (i, a) in view.active_animations.iter().enumerate() {
        let on = i == view.ui.anim_selected;
        let name = shape_name(view.active_shapes, a.target_shape_id);
        let title = format!("{}. [{}] {name}", i + 1, badge(a.class, ko));
        let timing = format!(
            "{} · {} ms + {} ms",
            trigger_label(a.trigger, ko),
            a.duration_ms,
            a.delay_ms
        );
        let id = a.ctn_id;
        rows.push(vec![cell(title, Some(AnimationRow(i)), on)]);
        rows.push(vec![
            cell(timing, Some(AnimationRow(i)), on),
            fixed("↑", AnimationUp(id), 3),
            fixed("↓", AnimationDown(id), 3),
            fixed(tr(ko, "Edit", "편집"), AnimationEdit(id), 6),
            fixed("×", AnimationDelete(id), 3),
        ]);
    }
    rows
}

/// The rows and keyboard focus of the open Transitions or Animations drawer.
fn drawer_rows(view: &StudioFrameView<'_>) -> Option<(Vec<Vec<Cell>>, Option<StudioHit>)> {
    match view.right_drawer?.kind {
        DrawerKind::Transitions => {
            let rows = transition_rows(view);
            let focus = view
                .ui
                .transition_selected
                .checked_sub(1)
                .and_then(|i| focusable(&rows).get(i).copied());
            Some((rows, focus))
        }
        DrawerKind::Animations => Some((animation_rows(view), None)),
        _ => None,
    }
}

/// The text view of the Transitions and Animations drawers.
pub fn render_text_drawer(
    frame: &mut Frame<'_>,
    area: Rect,
    view: &StudioFrameView<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    let Some((rows, focus)) = drawer_rows(view) else {
        return;
    };
    let s = &view.styles;
    let mut inactive = HitMap::new();
    let hits = if matches!(view.ui.edit_mode, EditMode::Normal) {
        hits
    } else {
        &mut inactive
    };
    hits.push(area, StudioHit::ModalCard);
    fill_surface(frame.buffer_mut(), area, s.sidebar_style());
    let scroll = view.right_drawer.map_or(0, |d| d.scroll);
    for (n, r, c) in place(area, &rows, scroll) {
        let button = n > 0 && c.hit.is_some();
        let mut style = match (n, c.on, button) {
            (0, ..) => s.title(true),
            (_, true, _) => s.brand_pill_style(false),
            (_, _, true) => s.keycap_style(),
            _ => s.secondary_style(),
        };
        if focus.is_some() && c.hit == focus {
            style = style.add_modifier(Modifier::REVERSED);
        }
        let label = inline(&c.label);
        let label = if button {
            format!(" {label} ")
        } else {
            label.into_owned()
        };
        paint_row(
            frame.buffer_mut(),
            r,
            &truncate_width(&label, r.width.into()),
            style,
        );
        if let Some(hit) = c.hit {
            hits.push(r, hit);
        }
    }
}

fn paint_drawer(view: &StudioFrameView<'_>, ctx: &mut DrawCtx<'_>, hits: &mut HitMap<StudioHit>) {
    let p = view.palette;
    ctx.surf.clear(p.chrome_drawer);
    let Some((rows, focus)) = drawer_rows(view) else {
        return;
    };
    let area = drawer_area(&view.layout);
    let mut inactive = HitMap::new();
    let hits = if matches!(view.ui.edit_mode, EditMode::Normal) {
        hits
    } else {
        &mut inactive
    };
    let mut bar = Chrome::new(view, area, ctx, hits);
    bar.register(area, StudioHit::ModalCard);
    let scroll = view.right_drawer.map_or(0, |d| d.scroll);
    for (n, r, c) in place(area, &rows, scroll) {
        match c.hit {
            Some(hit) if n > 0 => {
                bar.button(r, hit, &c.label, c.on);
                if focus == Some(hit) {
                    let [x, y, w, h] = bar.px(r);
                    bar.ctx.surf.stroke_rounded_rect(
                        [x + 1., y + 1., w - 2., h - 2.],
                        4.,
                        1.5,
                        p.accent,
                    );
                }
            }
            hit => {
                if let Some(hit) = hit {
                    bar.register(r, hit);
                }
                let (ink, role) = match n {
                    0 => (p.ink, UiFontRole::Primary),
                    _ => (p.ink_soft, UiFontRole::Secondary),
                };
                bar.label(r, &c.label, ink, role);
            }
        }
    }
}

pub fn paint_transitions_drawer(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    paint_drawer(view, ctx, hits)
}

pub fn paint_animations_drawer(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    paint_drawer(view, ctx, hits)
}

/// Esc, the wheel and the focused drawer's keys in the Transitions and
/// Animations drawers. Clicks go through the shared hit dispatch.
pub(super) fn handle_drawer_event(app: &mut StudioApp, event: &Event) -> Option<InputOutcome> {
    if !matches!(app.ui.edit_mode, EditMode::Normal) {
        return None;
    }
    let kind = app.right_drawer.as_ref()?.kind;
    match event {
        Event::Mouse(m)
            if matches!(
                m.kind,
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            ) && drawer_area(&app.layout).contains((m.column, m.row).into()) =>
        {
            let total = drawer_rows(&app.frame_view()).map_or(0, |(rows, _)| rows.len());
            let drawer = app.right_drawer.as_mut()?;
            drawer.scroll = match m.kind {
                MouseEventKind::ScrollDown => (drawer.scroll + 1).min(total.saturating_sub(2)),
                _ => drawer.scroll.saturating_sub(1),
            };
            Some(InputOutcome::Base)
        }
        Event::Key(k) if k.code == KeyCode::Esc => {
            app.right_drawer = None;
            app.drawer_focus = false;
            Some(InputOutcome::Base)
        }
        Event::Key(k) if app.drawer_focus && k.kind != KeyEventKind::Release => {
            let result = match kind {
                DrawerKind::Transitions => transition_key(app, *k),
                _ => animation_key(app, *k),
            };
            Some(match result {
                Ok(outcome) => outcome,
                Err(e) => {
                    app.toasts.error(e.to_string());
                    InputOutcome::Base
                }
            })
        }
        _ => None,
    }
}

fn transition_key(app: &mut StudioApp, k: KeyEvent) -> Result<InputOutcome> {
    use KeyCode::*;
    let (hits, rows_before) = {
        let view = app.frame_view();
        let rows = transition_rows(&view);
        let hits = focusable(&rows);
        let mut rows_before = vec![];
        for (n, row) in rows.iter().enumerate().skip(1) {
            rows_before.extend(row.iter().filter(|c| c.hit.is_some()).map(|_| n));
        }
        (hits, rows_before)
    };
    let len = hits.len();
    let sel = app.ui.transition_selected.min(len);
    let focused = sel.checked_sub(1).and_then(|i| hits.get(i).copied());
    let next = match (k.code, focused) {
        (Enter | Char(' '), Some(hit)) => {
            handle_hit(app, hit);
            return Ok(InputOutcome::Base);
        }
        (Left, Some(StudioHit::TransitionField(i))) => {
            change_field(app, i, -1)?;
            return Ok(InputOutcome::Base);
        }
        (Right, Some(StudioHit::TransitionField(i))) => {
            change_field(app, i, 1)?;
            return Ok(InputOutcome::Base);
        }
        (Down | Right | Tab, _) => (sel + 1).min(len),
        (Up | Left | BackTab, _) => sel.saturating_sub(1).max(1),
        _ => return Ok(InputOutcome::Ignored),
    };
    app.ui.transition_selected = next;
    // Keep the focused row in view below the fixed title.
    let visible = usize::from(drawer_area(&app.layout).height.saturating_sub(1)).max(1);
    if let (Some(row), Some(d)) = (
        next.checked_sub(1).and_then(|i| rows_before.get(i)),
        app.right_drawer.as_mut(),
    ) {
        let row = row - 1;
        if row < d.scroll {
            d.scroll = row;
        } else if row >= d.scroll + visible {
            d.scroll = row + 1 - visible;
        }
    }
    Ok(InputOutcome::Base)
}

fn animation_key(app: &mut StudioApp, k: KeyEvent) -> Result<InputOutcome> {
    use KeyCode::*;
    let (_, list) = animations(app)?;
    if list.is_empty() {
        return Ok(InputOutcome::Ignored);
    }
    let sel = app.ui.anim_selected.min(list.len() - 1);
    match k.code {
        Up => select_animation(app, sel.saturating_sub(1))?,
        Down => select_animation(app, (sel + 1).min(list.len() - 1))?,
        Enter => edit_animation(app, list[sel].ctn_id)?,
        Delete | Backspace => delete_animation(app, list[sel].ctn_id)?,
        _ => return Ok(InputOutcome::Ignored),
    }
    Ok(InputOutcome::Base)
}

/// Transition*, Animation*, ThemePicker* and MediaPlay hits.
pub fn handle_hit(app: &mut StudioApp, hit: StudioHit) -> InputOutcome {
    use StudioHit::*;
    let result = match hit {
        TransitionPreset(i) => TRANSITION_KINDS
            .get(i)
            .map_or(Ok(()), |kind| apply_preset(app, kind)),
        TransitionField(i) => change_field(app, i, 1),
        TransitionApplyAll => apply_to_all(app),
        AnimationRow(i) => select_animation(app, i),
        AnimationAdd => add_animation(app),
        AnimationEdit(id) => edit_animation(app, id),
        AnimationDelete(id) => delete_animation(app, id),
        AnimationUp(id) => move_animation(app, id, -1),
        AnimationDown(id) => move_animation(app, id, 1),
        ThemePickerRow(i) => {
            pick_row(app, i);
            Ok(())
        }
        ThemePickerBackdrop => {
            cancel_theme(app);
            Ok(())
        }
        MediaPlay(id) => play_media_shape(app, id),
        _ => return InputOutcome::Ignored,
    };
    if let Err(e) = result {
        app.toasts.error(e.to_string());
    }
    InputOutcome::Base
}

// Animations.

const CLASSES: [AnimationClass; 4] = [
    AnimationClass::Entrance,
    AnimationClass::Emphasis,
    AnimationClass::Exit,
    AnimationClass::MotionPath,
];
/// Effect labels with their preset ids; the class decides the behaviour.
const PRESETS: [(&str, u32); 8] = [
    ("Appear", 1),
    ("Fly In", 2),
    ("Fade", 10),
    ("Wipe", 22),
    ("Zoom", 23),
    ("Pulse", 26),
    ("Spin", 8),
    ("Line", 1),
];
const TRIGGERS: [AnimationTrigger; 3] = [
    AnimationTrigger::OnClick,
    AnimationTrigger::WithPrev,
    AnimationTrigger::AfterPrev,
];

fn animations(app: &StudioApp) -> Result<(u32, Vec<AnimationNode>)> {
    let slide_id = app.current_slide_id().context("No slide selected")?;
    Ok((slide_id, app.session.deck().slide_animations(slide_id)?))
}

fn select_animation(app: &mut StudioApp, i: usize) -> Result<()> {
    let (_, list) = animations(app)?;
    if let Some(a) = list.get(i) {
        app.ui.anim_selected = i;
        canvas_edit::select(app, [a.target_shape_id]);
    }
    Ok(())
}

/// The animation the ribbon acts on: the selected row, unless a shape the
/// row does not animate is selected, then that shape's first animation.
fn target_animation(app: &StudioApp) -> Result<AnimationNode> {
    let (_, list) = animations(app)?;
    let row = list.get(app.ui.anim_selected);
    let pick = match app.ui.selected_shape_id {
        Some(shape) if row.is_none_or(|a| a.target_shape_id != shape) => {
            list.iter().find(|a| a.target_shape_id == shape)
        }
        _ => row,
    };
    pick.cloned().context(tr(
        app.ui.ko,
        "No animation selected",
        "선택한 애니메이션이 없습니다",
    ))
}

fn add_animation(app: &mut StudioApp) -> Result<()> {
    ensure!(!app.read_only, "writes disabled by --read-only");
    let Some(shape) = app.ui.selected_shape_id else {
        let ko = app.ui.ko;
        app.toasts.info(tr(
            ko,
            "Select a shape to animate",
            "애니메이션을 적용할 도형을 선택하세요",
        ));
        return Ok(());
    };
    let dialog = animation_dialog(app, None, shape)?;
    app.open_dialog(dialog);
    Ok(())
}

fn edit_animation(app: &mut StudioApp, ctn_id: u32) -> Result<()> {
    let (_, list) = animations(app)?;
    let a = list
        .into_iter()
        .find(|a| a.ctn_id == ctn_id)
        .with_context(|| format!("Missing animation {ctn_id}"))?;
    let dialog = animation_dialog(app, Some(&a), a.target_shape_id)?;
    app.open_dialog(dialog);
    Ok(())
}

fn delete_animation(app: &mut StudioApp, ctn_id: u32) -> Result<()> {
    let (slide_id, list) = animations(app)?;
    let label = ActionId::AnimDelete.label(app.ui.ko);
    let edit = PptxEdit::DeleteAnimation { slide_id, ctn_id };
    if app.apply_labeled_edits(&[edit], Some(label), None)? {
        app.ui.anim_selected = app.ui.anim_selected.min(list.len().saturating_sub(2));
    }
    Ok(())
}

fn move_animation(app: &mut StudioApp, ctn_id: u32, delta: isize) -> Result<()> {
    let (slide_id, list) = animations(app)?;
    let at = list
        .iter()
        .position(|a| a.ctn_id == ctn_id)
        .with_context(|| format!("Missing animation {ctn_id}"))?;
    let Some(order) = at.checked_add_signed(delta).filter(|&i| i < list.len()) else {
        return Ok(());
    };
    let action = if delta < 0 {
        ActionId::AnimMoveUp
    } else {
        ActionId::AnimMoveDown
    };
    let edit = PptxEdit::ReorderAnimation {
        slide_id,
        ctn_id,
        order,
    };
    if app.apply_labeled_edits(&[edit], Some(action.label(app.ui.ko)), None)? {
        app.ui.anim_selected = order;
    }
    Ok(())
}

fn flatten(shapes: &[ShapeNode], out: &mut Vec<(u32, String)>) {
    for s in shapes {
        out.push((s.id, s.name.clone()));
        if let ShapeKind::Group { children, .. } = &s.kind {
            flatten(children, out);
        }
    }
}

/// The add or edit form; the shape choices' ids ride in payload_tag.
fn animation_dialog(
    app: &StudioApp,
    existing: Option<&AnimationNode>,
    shape: u32,
) -> Result<DialogState> {
    let ko = app.ui.ko;
    let slide_id = app.current_slide_id().context("No slide selected")?;
    let mut targets = vec![];
    flatten(&app.session.deck().shapes(slide_id)?, &mut targets);
    let a = existing.cloned().unwrap_or(AnimationNode {
        target_shape_id: shape,
        duration_ms: 500,
        ..Default::default()
    });
    let names: Vec<String> = targets
        .iter()
        .map(|(id, name)| format!("{name} (#{id})"))
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let target = targets
        .iter()
        .position(|t| t.0 == a.target_shape_id)
        .unwrap_or(0);
    let class = CLASSES.iter().position(|c| *c == a.class).unwrap_or(0);
    let preset = if a.class == AnimationClass::MotionPath {
        PRESETS.len() - 1
    } else {
        PRESETS[..PRESETS.len() - 1]
            .iter()
            .position(|p| p.1 == a.preset_id)
            .unwrap_or(0)
    };
    let trigger = TRIGGERS.iter().position(|t| *t == a.trigger).unwrap_or(0);
    let presets: Vec<&str> = PRESETS.iter().map(|p| p.0).collect();
    let fields = vec![
        DialogField::select("target", tr(ko, "Shape", "도형"), &names, target),
        DialogField::select(
            "class",
            tr(ko, "Type", "종류"),
            &[
                tr(ko, "Entrance", "나타내기"),
                tr(ko, "Emphasis", "강조"),
                tr(ko, "Exit", "끝내기"),
                tr(ko, "Motion path", "이동 경로"),
            ],
            class,
        ),
        DialogField::select("preset", tr(ko, "Effect", "효과"), &presets, preset),
        DialogField::select(
            "trigger",
            tr(ko, "Start", "시작"),
            &[
                tr(ko, "On click", "클릭할 때"),
                tr(ko, "With previous", "이전 효과와 함께"),
                tr(ko, "After previous", "이전 효과 다음에"),
            ],
            trigger,
        ),
        DialogField::number(
            "duration_ms",
            tr(ko, "Duration", "재생 시간"),
            a.duration_ms.into(),
            (Some(0.), Some(600_000.)),
            100.,
            "ms",
        ),
        DialogField::number(
            "delay_ms",
            tr(ko, "Delay", "지연"),
            a.delay_ms.into(),
            (Some(0.), Some(600_000.)),
            100.,
            "ms",
        ),
        DialogField::text(
            "motion_path",
            tr(ko, "Motion path", "이동 경로"),
            a.motion_path.clone().unwrap_or_default(),
        )
        .placeholder("M 0 0 L 0.25 0 E"),
    ];
    let title = match existing {
        Some(_) => tr(ko, "Edit animation", "애니메이션 편집"),
        None => ActionId::AddAnimation.label(ko),
    };
    let mut dialog = DialogState::new(DialogKind::AnimationEdit, ko, title, fields);
    dialog.target_id = Some(a.ctn_id);
    dialog.payload_tag = targets
        .iter()
        .map(|t| t.0.to_string())
        .collect::<Vec<_>>()
        .join(",");
    Ok(dialog)
}

fn submit_animation(app: &mut StudioApp, state: &DialogState) -> Result<()> {
    let (slide_id, list) = animations(app)?;
    let ctn_id = state.target_id.unwrap_or(0);
    let count = list.len();
    let old = list.into_iter().find(|a| ctn_id != 0 && a.ctn_id == ctn_id);
    let ids: Vec<u32> = state
        .payload_tag
        .split(',')
        .filter_map(|s| s.parse().ok())
        .collect();
    let target = *ids
        .get(state.selected("target"))
        .context("Choose a shape")?;
    let ms = |id: &str| {
        state
            .number(id)
            .filter(|v| v.is_finite() && *v >= 0.)
            .map(|v| v.round().min(f64::from(u32::MAX)) as u32)
            .with_context(|| format!("{id}: enter milliseconds"))
    };
    let class = CLASSES[state.selected("class").min(CLASSES.len() - 1)];
    let path = state.text("motion_path").trim();
    let animation = AnimationNode {
        ctn_id: old.as_ref().map_or(0, |a| a.ctn_id),
        target_shape_id: target,
        class,
        preset_id: PRESETS[state.selected("preset").min(PRESETS.len() - 1)].1,
        trigger: TRIGGERS[state.selected("trigger").min(TRIGGERS.len() - 1)],
        duration_ms: ms("duration_ms")?,
        delay_ms: ms("delay_ms")?,
        motion_path: (class == AnimationClass::MotionPath && !path.is_empty())
            .then(|| path.to_owned()),
        // A new effect plays last.
        ..old.unwrap_or(AnimationNode {
            order: count,
            ..Default::default()
        })
    };
    let edit = PptxEdit::UpsertAnimation {
        slide_id,
        animation,
    };
    app.apply_labeled_edits(&[edit], Some(state.title.as_str()), None)?;
    Ok(())
}

// Deck merge, compare and split.

const DECK_EXTS: [&str; 2] = ["pptx", "pptm"];

/// One-based slide numbers and ranges such as "1-3, 5" as zero-based indexes.
fn parse_slides(spec: &str, count: usize) -> Result<Vec<usize>> {
    let mut out = vec![];
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        let number = |s: &str| {
            s.trim()
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=count).contains(n))
                .with_context(|| format!("Slide {} is not between 1 and {count}", s.trim()))
        };
        let (a, b) = (number(a)?, number(b)?);
        ensure!(a <= b, "Range {part} runs backwards");
        out.extend(a - 1..b);
    }
    Ok(out)
}

fn slide_ids(deck: &PptxDeck) -> Vec<u32> {
    deck.slides().iter().map(|s| s.slide_id).collect()
}

fn slide_number(deck: &PptxDeck, id: Option<u32>) -> String {
    id.and_then(|id| deck.slides().iter().find(|s| s.slide_id == id))
        .map_or_else(|| "?".into(), |s| (s.index + 1).to_string())
}

/// A dialog's file, through the session's path scope.
fn scoped_file(app: &StudioApp, state: &DialogState, id: &str) -> Result<PathBuf> {
    popovers::picked(app, state, id)?.context(tr(app.ui.ko, "Choose a deck", "덱을 선택하세요"))
}

fn open_deck(path: &Path) -> Result<PptxDeck> {
    PptxDeck::open(path).with_context(|| format!("Cannot open {}", path.display()))
}

fn merge(app: &mut StudioApp, state: &DialogState) -> Result<()> {
    ensure!(!app.read_only, "writes disabled by --read-only");
    let source = open_deck(&scoped_file(app, state, "source")?)?;
    let all = slide_ids(&source);
    let ids: Vec<u32> = parse_slides(state.text("slides"), all.len())?
        .into_iter()
        .map(|i| all[i])
        .collect();
    let count = app.session.deck().slides().len();
    let at = state
        .number("at")
        .filter(|n| n.is_finite())
        .map_or(count, |n| (n.max(1.) as usize - 1).min(count));
    let (patch, replay) =
        app.session
            .deck()
            .merge_from(&source, &ids, Some(at), &EditOptions::default())?;
    let added = if ids.is_empty() { all.len() } else { ids.len() };
    let ko = app.ui.ko;
    if app.apply_package_patch(patch, replay, ActionId::MergeDeck.label(ko))? {
        app.toasts.success(if ko {
            format!("슬라이드 {added}개를 병합했습니다")
        } else {
            format!("Merged {added} slides")
        });
    }
    Ok(())
}

/// Compare with another deck and show the result as a read-only summary.
fn diff(app: &mut StudioApp, state: &DialogState) -> Result<()> {
    let ko = app.ui.ko;
    let path = scoped_file(app, state, "target")?;
    let target = open_deck(&path)?;
    let base = app.session.deck();
    let diff = base.diff_against(&target)?;
    let count = |k: DiffKind| diff.slides.iter().filter(|s| s.kind == k).count();
    let (added, removed, changed) = (
        count(DiffKind::Added),
        count(DiffKind::Removed),
        count(DiffKind::Changed),
    );
    let mut lines = vec![];
    if diff.core_properties_changed {
        lines.push(tr(ko, "Document properties changed", "문서 속성 변경").to_owned());
    }
    if diff.slide_size_changed {
        lines.push(tr(ko, "Slide size changed", "슬라이드 크기 변경").to_owned());
    }
    for s in &diff.slides {
        let head = match s.kind {
            DiffKind::Added => format!(
                "+ {} {}",
                tr(ko, "slide", "슬라이드"),
                slide_number(&target, s.target_slide_id)
            ),
            DiffKind::Removed => format!(
                "- {} {}",
                tr(ko, "slide", "슬라이드"),
                slide_number(base, s.base_slide_id)
            ),
            DiffKind::Changed => format!(
                "~ {} {}",
                tr(ko, "slide", "슬라이드"),
                slide_number(base, s.base_slide_id)
            ),
        };
        let mut parts = vec![];
        if s.moved {
            parts.push(tr(ko, "moved", "이동").to_owned());
        }
        for (list, en, kr) in [
            (&s.shapes_added, "shapes added", "도형 추가"),
            (&s.shapes_removed, "shapes removed", "도형 삭제"),
            (&s.shapes_changed, "shapes changed", "도형 변경"),
        ] {
            if !list.is_empty() {
                parts.push(format!("{} {}", list.len(), tr(ko, en, kr)));
            }
        }
        if s.notes_changed {
            parts.push(tr(ko, "notes", "메모").to_owned());
        }
        if s.comments_changed {
            parts.push(tr(ko, "comments", "댓글").to_owned());
        }
        lines.push(match parts.is_empty() {
            true => head,
            false => format!("{head}: {}", parts.join(", ")),
        });
    }
    if lines.is_empty() {
        lines.push(tr(ko, "No differences", "차이가 없습니다").to_owned());
    }
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let field = DialogField::multiline("summary", tr(ko, "Changes", "변경 사항"), lines.join("\n"));
    let mut result = DialogState::new(
        DialogKind::DiffDeck,
        ko,
        format!("{} · {name}", ActionId::DiffDeck.label(ko)),
        vec![field],
    );
    result.subtitle = Some(if ko {
        format!("추가 {added} · 삭제 {removed} · 변경 {changed}")
    } else {
        format!("{added} added · {removed} removed · {changed} changed")
    });
    result.confirm_label = tr(ko, "Close", "닫기").into();
    result.payload_tag = "result".into();
    app.open_dialog(result);
    Ok(())
}

/// Each slide, or each ";"-separated range, as part_01.pptx, part_02.pptx, ...
fn split(app: &mut StudioApp, state: &DialogState) -> Result<()> {
    ensure!(!app.read_only, "writes disabled by --read-only");
    let ko = app.ui.ko;
    let dir = app.scope.resolve(state.text("dir").trim())?;
    ensure!(dir.is_dir(), "{} is not a folder", dir.display());
    let deck = app.session.deck();
    let ids = slide_ids(deck);
    let groups: Vec<Vec<u32>> = match state.selected("mode") {
        0 => ids.iter().map(|&id| vec![id]).collect(),
        _ => state
            .text("ranges")
            .split(';')
            .filter(|g| !g.trim().is_empty())
            .map(|g| {
                Ok(parse_slides(g, ids.len())?
                    .into_iter()
                    .map(|i| ids[i])
                    .collect())
            })
            .collect::<Result<_>>()?,
    };
    ensure!(!groups.is_empty(), "Enter ranges such as 1-2; 3-4");
    let outputs: Vec<PathBuf> = (1..=groups.len())
        .map(|i| dir.join(format!("part_{i:02}.pptx")))
        .collect();
    for out in &outputs {
        app.session.check_export_path(out)?;
        ensure!(!out.exists(), "{} already exists", out.display());
    }
    let parts = deck.split_slides(&groups)?;
    for (out, bytes) in outputs.iter().zip(&parts) {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(out)
            .with_context(|| format!("Cannot write {}", out.display()))?
            .write_all(bytes)?;
    }
    app.toasts.success(if ko {
        format!("{}개 파일을 {}에 저장했습니다", parts.len(), dir.display())
    } else {
        format!("Wrote {} decks to {}", parts.len(), dir.display())
    });
    Ok(())
}

// Custom shows.

fn custom_shows_dialog(app: &StudioApp) -> Result<DialogState> {
    let ko = app.ui.ko;
    let deck = app.session.deck();
    let shows = deck.custom_shows_full()?;
    let mut names = vec![tr(ko, "New show", "새 쇼").to_owned()];
    names.extend(shows.iter().map(|s| s.name.clone()));
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let fields = vec![
        DialogField::select("show", tr(ko, "Show", "쇼"), &names, 0),
        DialogField::text(
            "name",
            tr(ko, "Name (blank keeps it)", "이름 (비우면 유지)"),
            "",
        ),
        DialogField::text(
            "slides",
            tr(
                ko,
                "Slides such as 1, 3-5 (blank keeps them)",
                "슬라이드 예: 1, 3-5 (비우면 유지)",
            ),
            "",
        ),
        DialogField::choice(
            "action",
            tr(ko, "Action", "작업"),
            &[
                tr(ko, "Save", "저장"),
                tr(ko, "Delete", "삭제"),
                tr(ko, "Play", "재생"),
            ],
            0,
        ),
    ];
    let mut dialog = DialogState::new(
        DialogKind::CustomShows,
        ko,
        ActionId::ManageCustomShows.label(ko),
        fields,
    );
    dialog.subtitle = Some(match shows.is_empty() {
        true => tr(ko, "No custom shows yet", "사용자 지정 쇼가 없습니다").to_owned(),
        false => shows
            .iter()
            .map(|s| {
                let numbers: Vec<_> = s
                    .slide_ids
                    .iter()
                    .map(|&id| slide_number(deck, Some(id)))
                    .collect();
                format!("{}: {}", s.name, numbers.join(", "))
            })
            .collect::<Vec<_>>()
            .join(" · "),
    });
    Ok(dialog)
}

fn submit_custom_show(app: &mut StudioApp, state: &DialogState) -> Result<()> {
    let ko = app.ui.ko;
    let shows = app.session.deck().custom_shows_full()?;
    let existing = state
        .selected("show")
        .checked_sub(1)
        .and_then(|i| shows.get(i))
        .cloned();
    let label = Some(state.title.as_str());
    match state.selected("action") {
        1 => {
            let show =
                existing.context(tr(ko, "Choose a show to delete", "삭제할 쇼를 선택하세요"))?;
            app.apply_labeled_edits(&[PptxEdit::DeleteCustomShow { id: show.id }], label, None)?;
        }
        2 => {
            let show = existing.or_else(|| shows.first().cloned()).context(tr(
                ko,
                "Add a custom show first",
                "먼저 사용자 지정 쇼를 추가하세요",
            ))?;
            play_show(app, show);
        }
        _ => {
            let ids = slide_ids(app.session.deck());
            let name = Some(state.text("name").trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| existing.as_ref().map(|s| s.name.clone()))
                .context(tr(ko, "Name the show", "쇼 이름을 입력하세요"))?;
            let slides = state.text("slides");
            let slide_ids: Vec<u32> = match (slides.trim().is_empty(), &existing) {
                (true, Some(show)) => show.slide_ids.clone(),
                _ => parse_slides(slides, ids.len())?
                    .into_iter()
                    .map(|i| ids[i])
                    .collect(),
            };
            ensure!(
                !slide_ids.is_empty(),
                "{}",
                tr(
                    ko,
                    "List the slides to show",
                    "보여 줄 슬라이드를 입력하세요"
                )
            );
            let id = existing.as_ref().map_or_else(
                || shows.iter().map(|s| s.id + 1).max().unwrap_or(0),
                |s| s.id,
            );
            let spec = CustomShowSpec {
                id,
                name,
                slide_ids,
            };
            app.apply_labeled_edits(&[PptxEdit::UpsertCustomShow(spec)], label, None)?;
        }
    }
    Ok(())
}

fn play_custom_show(app: &mut StudioApp) -> Result<()> {
    let ko = app.ui.ko;
    let Some(show) = app.session.deck().custom_shows_full()?.into_iter().next() else {
        app.toasts.info(tr(
            ko,
            "No custom shows yet. Add one first.",
            "사용자 지정 쇼가 없습니다. 먼저 추가하세요.",
        ));
        open_dialog(app, DialogKind::CustomShows);
        return Ok(());
    };
    play_show(app, show);
    Ok(())
}

/// Start the slideshow on the show's first slide, limited to its slides.
fn play_show(app: &mut StudioApp, spec: CustomShowSpec) {
    app.start_slideshow(true);
    let first = spec.slide_ids.iter().find_map(|id| {
        app.session
            .deck()
            .slides()
            .iter()
            .find(|s| s.slide_id == *id)
            .map(|s| s.index)
    });
    if let Some(show) = app.ui.slideshow.as_mut() {
        if let Some(index) = first {
            show.slide_index = index;
        }
        show.custom_show_slides = Some(spec.slide_ids);
        show.custom_show_name = Some(spec.name);
    }
}

// Theme variant.

const THEME_COLORS: [(&str, &str, &str); 10] = [
    ("dk1", "Dark 1", "어둡게 1"),
    ("lt1", "Light 1", "밝게 1"),
    ("dk2", "Dark 2", "어둡게 2"),
    ("lt2", "Light 2", "밝게 2"),
    ("accent1", "Accent 1", "강조 1"),
    ("accent2", "Accent 2", "강조 2"),
    ("accent3", "Accent 3", "강조 3"),
    ("accent4", "Accent 4", "강조 4"),
    ("accent5", "Accent 5", "강조 5"),
    ("accent6", "Accent 6", "강조 6"),
];
const THEME_FONTS: [(&str, &str, &str); 4] = [
    ("+mj-lt", "Heading font", "제목 글꼴"),
    ("+mn-lt", "Body font", "본문 글꼴"),
    (
        "+mj-ea",
        "Heading font (East Asian)",
        "제목 글꼴 (동아시아)",
    ),
    ("+mn-ea", "Body font (East Asian)", "본문 글꼴 (동아시아)"),
];

/// The active slide's theme, which prefills the form.
fn active_theme(app: &StudioApp) -> Result<(Option<String>, bitefoundry_pptx::Theme)> {
    let slide_id = app.current_slide_id().context("No slide selected")?;
    let slide = app.session.deck().slide_resolved(slide_id)?.slide;
    Ok((slide.master_part, slide.theme))
}

fn hex(c: &bitefoundry_pptx::RgbaColor) -> String {
    format!("#{:02X}{:02X}{:02X}", c.r, c.g, c.b)
}

fn theme_variant_dialog(app: &StudioApp) -> Result<DialogState> {
    let ko = app.ui.ko;
    let (master_part, theme) = active_theme(app)?;
    let masters = app.session.deck().masters();
    ensure!(!masters.is_empty(), "This deck has no slide master");
    let names: Vec<String> = masters
        .iter()
        .enumerate()
        .map(|(i, m)| match m.name.as_deref().filter(|n| !n.is_empty()) {
            Some(name) => name.to_owned(),
            None => format!("{} {}", tr(ko, "Master", "마스터"), i + 1),
        })
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let current = masters
        .iter()
        .position(|m| Some(&m.part_path) == master_part.as_ref())
        .unwrap_or(0);
    let mut fields = vec![DialogField::select(
        "master",
        tr(ko, "Slide master", "슬라이드 마스터"),
        &names,
        current,
    )];
    for (slot, en, kr) in THEME_COLORS {
        let value = theme.colors.get(slot).map(hex).unwrap_or_default();
        fields.push(DialogField::color(slot, tr(ko, en, kr), &value, true));
    }
    for (slot, en, kr) in THEME_FONTS {
        let value = theme.fonts.get(slot).cloned().unwrap_or_default();
        fields.push(DialogField::text(slot, tr(ko, en, kr), value));
    }
    let mut dialog = DialogState::new(
        DialogKind::ThemeVariant,
        ko,
        ActionId::EditThemeVariant.label(ko),
        fields,
    );
    dialog.subtitle = Some(
        tr(
            ko,
            "Blank or unchanged fields keep the master's value",
            "비우거나 바꾸지 않은 칸은 마스터의 값을 유지합니다",
        )
        .into(),
    );
    Ok(dialog)
}

/// Only the colors and fonts that differ from the form's starting values.
fn submit_theme_variant(app: &mut StudioApp, state: &DialogState) -> Result<()> {
    let (_, theme) = active_theme(app)?;
    let master_part = app
        .session
        .deck()
        .masters()
        .get(state.selected("master"))
        .context("Choose a slide master")?
        .part_path
        .clone();
    let mut colors = BTreeMap::new();
    for (slot, ..) in THEME_COLORS {
        let raw = state.text(slot).trim();
        if raw.is_empty()
            || theme
                .colors
                .get(slot)
                .is_some_and(|c| hex(c).eq_ignore_ascii_case(raw))
        {
            continue;
        }
        let rgb =
            parse_hex(raw).with_context(|| format!("{slot}: enter a color such as #1F4E79"))?;
        colors.insert(slot.to_owned(), ColorSpec::Srgb(rgb, vec![]));
    }
    let mut fonts = BTreeMap::new();
    for (slot, ..) in THEME_FONTS {
        let value = state.text(slot).trim();
        if !value.is_empty() && theme.fonts.get(slot).map(String::as_str) != Some(value) {
            fonts.insert(slot.to_owned(), value.to_owned());
        }
    }
    if colors.is_empty() && fonts.is_empty() {
        let ko = app.ui.ko;
        app.toasts
            .info(tr(ko, "Nothing changed", "바뀐 내용이 없습니다"));
        return Ok(());
    }
    let edit = PptxEdit::SetThemeVariant {
        master_part,
        colors,
        fonts,
    };
    app.apply_labeled_edits(&[edit], Some(state.title.as_str()), None)?;
    Ok(())
}

// Preferences.

/// The built-in themes, with the current one first when it is not built in.
fn theme_choices(current: &str) -> Vec<(String, String)> {
    let mut out: Vec<_> = builtin_entries()
        .into_iter()
        .map(|e| (e.id, e.label))
        .collect();
    if !out.iter().any(|(id, _)| id == current) {
        out.insert(0, (current.to_owned(), current.to_owned()));
    }
    out
}

fn preferences_dialog(app: &StudioApp) -> DialogState {
    let ko = app.ui.ko;
    let p = from_app(app);
    let themes = theme_choices(&p.theme_id);
    let labels: Vec<&str> = themes.iter().map(|t| t.1.as_str()).collect();
    let theme = themes.iter().position(|t| t.0 == p.theme_id).unwrap_or(0);
    let fields = vec![
        DialogField::select("theme_id", tr(ko, "App theme", "앱 테마"), &labels, theme),
        DialogField::checkbox("ko", "한국어 / Korean", p.ko),
        DialogField::select(
            "ruler_unit",
            tr(ko, "Ruler unit", "눈금자 단위"),
            &["cm", "inch"],
            usize::from(p.ruler_unit == RulerUnit::Inch),
        ),
        DialogField::checkbox(
            "snap_enabled",
            tr(ko, "Snap to grid and guides", "눈금과 안내선에 맞춤"),
            p.snap_enabled,
        ),
        DialogField::checkbox(
            "show_rulers",
            tr(ko, "Show rulers", "눈금자 표시"),
            p.show_rulers,
        ),
        DialogField::checkbox(
            "show_gridlines",
            tr(ko, "Show gridlines", "눈금선 표시"),
            p.show_gridlines,
        ),
        DialogField::checkbox(
            "show_guides",
            tr(ko, "Show guides", "안내선 표시"),
            p.show_guides,
        ),
        DialogField::text(
            "comment_author",
            tr(ko, "Comment author", "댓글 작성자"),
            p.comment_author,
        ),
        DialogField::checkbox(
            "mouse_capture",
            tr(ko, "Capture the mouse", "마우스 사용"),
            p.mouse_capture,
        ),
        DialogField::checkbox(
            "default_zoom_fit",
            tr(ko, "Fit slide to window", "슬라이드를 창에 맞춤"),
            p.default_zoom_fit,
        ),
        DialogField::number(
            "default_zoom",
            tr(ko, "Zoom", "확대/축소"),
            f64::from(p.default_zoom),
            (Some(0.1), Some(10.)),
            0.1,
            "×",
        ),
    ];
    DialogState::new(
        DialogKind::Preferences,
        ko,
        ActionId::OpenPreferences.label(ko),
        fields,
    )
}

fn submit_preferences(app: &mut StudioApp, state: &DialogState) -> Result<()> {
    let themes = theme_choices(&app.ui.theme_id);
    let zoom = state
        .number("default_zoom")
        .filter(|z| z.is_finite())
        .context("Zoom: enter a number from 0.1 to 10")?;
    let prefs = Preferences {
        theme_id: themes
            .get(state.selected("theme_id"))
            .map_or_else(|| app.ui.theme_id.clone(), |t| t.0.clone()),
        ko: state.checked("ko"),
        ruler_unit: match state.selected("ruler_unit") {
            1 => RulerUnit::Inch,
            _ => RulerUnit::Cm,
        },
        snap_enabled: state.checked("snap_enabled"),
        show_rulers: state.checked("show_rulers"),
        show_gridlines: state.checked("show_gridlines"),
        show_guides: state.checked("show_guides"),
        comment_author: state.text("comment_author").trim().to_owned(),
        mouse_capture: state.checked("mouse_capture"),
        default_zoom_fit: state.checked("default_zoom_fit"),
        default_zoom: zoom.clamp(0.1, 10.) as f32,
    };
    apply_to_app(app, &prefs);
    save(&prefs, app.read_only)?;
    if app.read_only {
        let ko = app.ui.ko;
        app.toasts.info(tr(
            ko,
            "Applied for this session (read-only)",
            "이번 세션에만 적용했습니다 (읽기 전용)",
        ));
    }
    Ok(())
}

// Dialogs.

fn build_dialog(app: &StudioApp, kind: DialogKind) -> Result<DialogState> {
    let ko = app.ui.ko;
    Ok(match kind {
        DialogKind::MergeDeck => {
            let end = app.session.deck().slides().len() as f64 + 1.;
            let fields = vec![
                DialogField::file_list(
                    "source",
                    tr(ko, "Deck to insert", "삽입할 덱"),
                    app.browse_dir(),
                    &DECK_EXTS,
                )
                .required(),
                DialogField::text(
                    "slides",
                    tr(
                        ko,
                        "Slides such as 1-3, 5 (blank: all)",
                        "슬라이드 예: 1-3, 5 (비우면 전체)",
                    ),
                    "",
                ),
                DialogField::number(
                    "at",
                    tr(ko, "Insert at slide", "삽입 위치 (슬라이드)"),
                    end,
                    (Some(1.), Some(end)),
                    1.,
                    "",
                ),
            ];
            DialogState::new(kind, ko, ActionId::MergeDeck.label(ko), fields)
        }
        DialogKind::DiffDeck => {
            let field = DialogField::file_list(
                "target",
                tr(ko, "Compare with", "비교할 덱"),
                app.browse_dir(),
                &DECK_EXTS,
            )
            .required();
            DialogState::new(kind, ko, ActionId::DiffDeck.label(ko), vec![field])
        }
        DialogKind::SplitDeck => {
            let fields = vec![
                DialogField::text(
                    "dir",
                    tr(ko, "Output folder", "저장 폴더"),
                    app.browse_dir().display().to_string(),
                )
                .required(),
                DialogField::select(
                    "mode",
                    tr(ko, "Split", "나누기"),
                    &[
                        tr(ko, "Every slide", "슬라이드마다"),
                        tr(ko, "Ranges", "범위"),
                    ],
                    0,
                ),
                DialogField::text("ranges", tr(ko, "Ranges", "범위"), "").placeholder("1-2; 3-4"),
            ];
            DialogState::new(kind, ko, ActionId::SplitDeck.label(ko), fields)
        }
        DialogKind::CustomShows => custom_shows_dialog(app)?,
        DialogKind::ThemeVariant => theme_variant_dialog(app)?,
        DialogKind::Preferences => preferences_dialog(app),
        _ => bail!("{kind:?} has no form here"),
    })
}

/// Open the MergeDeck, DiffDeck, SplitDeck, CustomShows, ThemeVariant or
/// Preferences form; a failure becomes a toast.
pub fn open_dialog(app: &mut StudioApp, kind: DialogKind) {
    match build_dialog(app, kind) {
        Ok(dialog) => app.open_dialog(dialog),
        Err(e) => app.toasts.error(e.to_string()),
    }
}

/// MergeDeck, DiffDeck, SplitDeck, Preferences, ThemeVariant, AnimationEdit
/// and CustomShows dialogs.
pub fn submit_dialog(app: &mut StudioApp, state: &DialogState) -> Result<()> {
    match state.kind {
        DialogKind::MergeDeck => merge(app, state),
        // The comparison result only closes.
        DialogKind::DiffDeck if state.payload_tag == "result" => Ok(()),
        DialogKind::DiffDeck => diff(app, state),
        DialogKind::SplitDeck => split(app, state),
        DialogKind::Preferences => submit_preferences(app, state),
        DialogKind::ThemeVariant => submit_theme_variant(app, state),
        DialogKind::AnimationEdit => submit_animation(app, state),
        DialogKind::CustomShows => submit_custom_show(app, state),
        _ => bail!("{} is not available yet", state.title),
    }
}

// App theme picker.

fn open_theme_picker(app: &mut StudioApp) {
    let current = app.ui.theme_id.clone();
    let catalog = ThemeCatalog {
        entries: builtin_entries(),
    };
    app.theme_picker = Some(ThemePickerState::new(catalog, &current).with_original(current));
    app.ui.edit_mode = EditMode::ThemePicker;
}

fn close_theme_picker(app: &mut StudioApp) {
    app.theme_picker = None;
    app.ui.edit_mode = EditMode::Normal;
}

/// Keep id and save the preferences; a read-only session keeps it unsaved.
fn confirm_theme(app: &mut StudioApp, id: &str) {
    app.set_app_theme(id);
    close_theme_picker(app);
    let _ = save(&from_app(app), app.read_only);
}

fn cancel_theme(app: &mut StudioApp) {
    if let Some(id) = app
        .theme_picker
        .as_ref()
        .map(|p| p.original_theme_id().to_owned())
    {
        app.set_app_theme(&id);
    }
    close_theme_picker(app);
}

/// A click previews a row; a second click on the highlighted row keeps it.
fn pick_row(app: &mut StudioApp, i: usize) {
    let Some(picker) = app.theme_picker.as_mut() else {
        return;
    };
    if picker.selected == i {
        if let Some(id) = picker.confirm().map(|e| e.id.clone()) {
            confirm_theme(app, &id);
        }
    } else if let Some(id) = picker.select_filtered(i).map(|e| e.id.clone()) {
        app.set_app_theme(&id);
    }
}

fn rgba(c: Color) -> Option<[u8; 4]> {
    match c {
        Color::Rgb(r, g, b) => Some([r, g, b, 255]),
        _ => None,
    }
}

/// The theme picker over area, the whole terminal; returns the caret cell
/// while the filter is being typed.
pub fn paint_theme_picker_pixel(
    view: &StudioFrameView<'_>,
    area: Rect,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) -> Option<(u16, u16)> {
    use UiFontRole::*;
    let p = view.palette;
    let ko = view.ui.ko;
    let mut bar = Chrome::new(view, area, ctx, hits);
    bar.register(area, StudioHit::ThemePickerBackdrop);
    let dim = bar.px(area);
    bar.ctx.surf.fill_rect(dim, [0, 0, 0, 140]);
    let picker = view.theme_picker?;
    let list = picker.filtered.len().clamp(1, 14) as u16;
    let (w, h) = (
        area.width.saturating_sub(4).min(60),
        (list + 5).min(area.height.saturating_sub(2)),
    );
    let card = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    );
    bar.register(card, StudioHit::ModalCard);
    let rect = bar.px(card);
    bar.ctx.surf.shadow(rect, 10.);
    bar.ctx
        .surf
        .fill_rounded_rect(rect, 10., p.surface_elevated);
    bar.ctx
        .surf
        .stroke_rounded_rect(rect, 10., 1., p.popover_border);
    let mut body = card.inner(Margin::new(2, 1));
    bar.label(
        chrome_rows(&mut body, 1),
        tr(ko, "App Theme", "앱 테마"),
        p.ink,
        Primary,
    );
    let filter_row = chrome_rows(&mut body, 1);
    let filter = format!("/ {}", picker.query);
    let hint = match (picker.filter_active, picker.query.is_empty()) {
        (false, true) => tr(ko, "Type to filter", "입력하여 찾기").to_owned(),
        _ => filter.clone(),
    };
    bar.label(filter_row, &hint, p.ink_soft, Secondary);
    let footer = trailing_row(&mut body);
    bar.label(
        footer,
        tr(ko, "Enter apply · Esc cancel", "Enter 적용 · Esc 취소"),
        p.muted,
        Secondary,
    );
    let n = usize::from(body.height).max(1);
    let sel = picker.selected;
    let top = if sel >= picker.scroll + n {
        sel + 1 - n
    } else {
        picker.scroll.min(sel)
    };
    for (row, (i, &entry)) in body
        .rows()
        .zip(picker.filtered.iter().enumerate().skip(top))
    {
        let Some(e) = picker.entries.get(entry) else {
            continue;
        };
        let hit = StudioHit::ThemePickerRow(i);
        bar.register(row, hit);
        let [x, y, rw, rh] = bar.px(row);
        let fill = match (i == sel, bar.hover == Some(hit)) {
            (true, _) => Some(p.accent_soft),
            (false, true) => Some(p.btn_hover),
            _ => None,
        };
        if let Some(fill) = fill {
            bar.ctx.surf.fill_rounded_rect([x, y, rw, rh], 4., fill);
        }
        let mut label = row;
        let swatches = trailing(&mut label, 7);
        let tag = trailing(&mut label, 7);
        let name = match e.id == picker.active_id {
            true => format!("{} ✓", e.label),
            false => e.label.clone(),
        };
        let ink = if i == sel { p.accent } else { p.ink };
        bar.label(label, &name, ink, Primary);
        let light = match e.is_light {
            true => tr(ko, "light", "밝음"),
            false => tr(ko, "dark", "어두움"),
        };
        bar.label(tag, light, p.ink_soft, Secondary);
        let [sx, sy, sw, sh] = bar.px(swatches);
        let r = (sh * 0.28).min(sw / 7.);
        let t = &e.tokens;
        let bg = if t.bg_canvas == Color::Reset {
            t.sidebar_surface_bg()
        } else {
            t.bg_canvas
        };
        for (k, color) in [bg, t.fg_primary, t.accent].into_iter().enumerate() {
            if let Some(color) = rgba(color) {
                let cx = sx + sw * (0.2 + 0.3 * k as f32);
                let cy = sy + sh / 2.;
                bar.ctx.surf.fill_circle(cx, cy, r + 1., p.popover_border);
                bar.ctx.surf.fill_circle(cx, cy, r, color);
            }
        }
    }
    picker
        .filter_active
        .then(|| (filter_row.x + bar.width(&filter, Secondary), filter_row.y))
}

/// The last row of area, taken off its bottom.
fn trailing_row(area: &mut Rect) -> Rect {
    let height = area.height.min(1);
    area.height -= height;
    Rect {
        y: area.bottom(),
        height,
        ..*area
    }
}

fn apply_picker_outcome(app: &mut StudioApp, outcome: ThemePickerOutcome) -> InputOutcome {
    match outcome {
        ThemePickerOutcome::None => return InputOutcome::Ignored,
        ThemePickerOutcome::PreviewChanged(id) => {
            app.set_app_theme(&id);
        }
        ThemePickerOutcome::Confirmed(id) => confirm_theme(app, &id),
        ThemePickerOutcome::Cancelled { revert_to } => {
            app.set_app_theme(&revert_to);
            close_theme_picker(app);
        }
        ThemePickerOutcome::FilterChanged => {}
    }
    InputOutcome::Base
}

/// Up and Down preview, Enter keeps the theme, Esc restores the first one;
/// typing filters.
pub fn handle_theme_picker_key(app: &mut StudioApp, key: KeyEvent) -> InputOutcome {
    let Some(picker) = app.theme_picker.as_mut() else {
        close_theme_picker(app);
        return InputOutcome::Base;
    };
    let outcome = picker.handle_key(key);
    apply_picker_outcome(app, outcome)
}

pub fn handle_theme_picker_paste(app: &mut StudioApp, text: &str) -> InputOutcome {
    let Some(picker) = app.theme_picker.as_mut() else {
        close_theme_picker(app);
        return InputOutcome::Base;
    };
    let outcome = picker.handle_paste(text);
    apply_picker_outcome(app, outcome)
}

pub fn handle_theme_picker_mouse(
    app: &mut StudioApp,
    mouse: MouseEvent,
    _area: Rect,
) -> InputOutcome {
    let hit = app.hits.hit(mouse.column, mouse.row);
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => match hit {
            Some(StudioHit::ThemePickerRow(i)) => pick_row(app, i),
            Some(StudioHit::ThemePickerBackdrop) => cancel_theme(app),
            _ => return InputOutcome::Ignored,
        },
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
            let Some(picker) = app.theme_picker.as_mut() else {
                return InputOutcome::Ignored;
            };
            let entry = match mouse.kind {
                MouseEventKind::ScrollUp => picker.move_up(),
                _ => picker.move_down(),
            };
            if let Some(id) = entry.map(|e| e.id.clone()) {
                app.set_app_theme(&id);
            }
        }
        MouseEventKind::Moved if app.ui.hover != hit => app.ui.hover = hit,
        _ => return InputOutcome::Ignored,
    }
    InputOutcome::Base
}

// Media playback.

/// The extensions a copied media file may carry.
const MEDIA_EXTS: [&str; 9] = [
    "mp4", "m4a", "mp3", "wav", "ogg", "webm", "wmv", "wma", "mov",
];

/// "{shape}-{stem}.{ext}": the stem in ASCII letters, digits, "-" and "_",
/// the extension a known media format's, else "bin".
pub fn media_file_name(shape_id: u32, name: &str, part: &str, mime: Option<&str>) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let raw_stem = match base.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s,
        _ => base,
    };
    let stem: String = raw_stem
        .chars()
        .map(|c| match c.is_ascii_alphanumeric() || c == '-' {
            true => c,
            false => '_',
        })
        .take(40)
        .collect();
    let stem = stem.trim_matches('_');
    let stem = if stem.is_empty() { "media" } else { stem };
    let known = |e: &str| MEDIA_EXTS.contains(&e).then(|| e.to_owned());
    let ext = Path::new(part)
        .extension()
        .and_then(|e| e.to_str())
        .and_then(|e| known(&e.to_ascii_lowercase()))
        .or_else(|| {
            mime.and_then(bitefoundry_pptx::media::extension_for)
                .and_then(known)
        })
        .unwrap_or_else(|| "bin".into());
    format!("{shape_id}-{stem}.{ext}")
}

/// Copy the audio or video of shape_id on the current slide into the
/// session's temporary folder and return the copy's path.
pub fn extract_media(app: &mut StudioApp, shape_id: u32) -> Result<PathBuf> {
    let ko = app.ui.ko;
    let slide_id = app.current_slide_id().context("No slide selected")?;
    let deck = app.session.deck();
    let shapes = deck.shapes(slide_id)?;
    let shape = canvas_edit::find_shape(&shapes, shape_id)
        .with_context(|| format!("Missing shape {shape_id}"))?;
    let ShapeKind::Picture {
        media: Some(media), ..
    } = &shape.kind
    else {
        bail!("{} has no audio or video", shape.name);
    };
    let part = media.media_part_path.as_deref().context(tr(
        ko,
        "Linked media plays from its own file",
        "연결된 미디어는 원본 파일에서 재생됩니다",
    ))?;
    let bytes = deck.read_part_cached(part)?;
    let name = media_file_name(
        shape_id,
        media.name.as_deref().unwrap_or(&shape.name),
        part,
        media.mime.as_deref(),
    );
    if app.temp_media_dir.is_none() {
        let dir = tempfile::Builder::new().prefix("pptx-media-").tempdir()?;
        app.temp_media_dir = Some(dir);
    }
    let dir = app.temp_media_dir.as_ref().context("No media folder")?;
    let path = dir.path().join(name);
    std::fs::write(&path, &bytes[..])
        .with_context(|| format!("Cannot write {}", path.display()))?;
    Ok(path)
}

/// Copy the media out and open it in the system's player.
pub fn play_media_shape(app: &mut StudioApp, shape_id: u32) -> Result<()> {
    let path = extract_media(app, shape_id)?;
    bitefoundry_runtime::desktop::open_local_file(&path)
        .map_err(|e| anyhow::anyhow!("Cannot open the player: {e}"))?;
    Ok(())
}

/// Remove media extracted for playback.
pub fn cleanup_temp_media(app: &mut StudioApp) {
    app.temp_media_dir.take();
}

// Commands.

/// Draw, transition, animation, deck, theme variant, media, custom show,
/// theme picker and preferences commands; false when not handled.
pub fn handle_action(app: &mut StudioApp, action: ActionId) -> Result<bool> {
    use ActionId::*;
    let ko = app.ui.ko;
    if app.read_only
        && matches!(
            action,
            MergeDeck | SplitDeck | EditThemeVariant | InsertMedia
        )
    {
        bail!("writes disabled by --read-only");
    }
    match action {
        DrawSelect | DrawPen | DrawHighlighter | DrawEraser => {
            app.ui.draw_tool = match action {
                DrawPen => DrawTool::Pen,
                DrawHighlighter => DrawTool::Highlighter,
                DrawEraser => DrawTool::Eraser,
                _ => DrawTool::Select,
            };
            app.ui.draw_draft_pt.clear();
        }
        DrawColor => {
            let next = INK
                .iter()
                .position(|c| *c == app.ui.draw_color)
                .map_or(0, |i| (i + 1) % INK.len());
            let [r, g, b] = INK[next];
            app.ui.draw_color = INK[next];
            app.toasts
                .info(format!("{} #{r:02X}{g:02X}{b:02X}", DrawColor.label(ko)));
        }
        TransitionNone => apply_preset(app, "none")?,
        TransitionFade => apply_preset(app, "fade")?,
        TransitionPush => apply_preset(app, "push")?,
        TransitionWipe => apply_preset(app, "wipe")?,
        TransitionMorph => apply_preset(app, "morph")?,
        TransitionApplyAll => apply_to_all(app)?,
        AddAnimation => add_animation(app)?,
        AnimMoveUp => move_animation(app, target_animation(app)?.ctn_id, -1)?,
        AnimMoveDown => move_animation(app, target_animation(app)?.ctn_id, 1)?,
        AnimDelete => delete_animation(app, target_animation(app)?.ctn_id)?,
        MergeDeck => open_dialog(app, DialogKind::MergeDeck),
        DiffDeck => open_dialog(app, DialogKind::DiffDeck),
        SplitDeck => open_dialog(app, DialogKind::SplitDeck),
        EditThemeVariant => open_dialog(app, DialogKind::ThemeVariant),
        ManageCustomShows => open_dialog(app, DialogKind::CustomShows),
        OpenPreferences => open_dialog(app, DialogKind::Preferences),
        InsertMedia => {
            let dialog = popovers::media_dialog(app);
            app.open_dialog(dialog);
        }
        PlayCustomShow => play_custom_show(app)?,
        OpenThemePicker => open_theme_picker(app),
        _ => return Ok(false),
    }
    Ok(true)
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
