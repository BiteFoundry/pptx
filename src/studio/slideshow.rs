//! Full-screen playback. Pointer movement only changes the canvas overlay.
use super::geom::{DrawTool, InkAnnotStroke};
use super::{SlideshowState, StudioApp, StudioFrameView, SLOT_CANVAS, SLOT_KITTY_BASES};
use crate::render::{render_scene_to_surface_filtered, MediaCache, SlideScene};
use bitefoundry_media::{render_halfblocks_rgba, PixelLayerTracker, TerminalImageProtocol};
use bitefoundry_pixel_ui::{
    ui_font_px, PixelCompositor, PixelSurface, RegionSpec, StudioPalette, UiFontRole,
};
use bitefoundry_pptx::{
    AnimationClass, AnimationNode, AnimationTrigger, HyperlinkAction, PptxDeck,
};
use bitefoundry_runtime::{sanitize_terminal_inline, sanitize_terminal_text};
use bitefoundry_tui_chrome::{fill_surface, is_actionable_key, truncate_width, wrap_plain_text};
use cosmic_text::{Attrs, Buffer, Color as Ink, FontSystem, Metrics, Shaping, SwashCache, Wrap};
use ratatui::{
    buffer::Buffer as Cells,
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind},
    layout::{Margin, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Widget},
    Frame,
};
use std::{
    cell::RefCell,
    collections::BTreeSet,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlideshowOutcome {
    Handled,
    RedrawBase,
    RedrawOverlay,
    Exited,
    Ignored,
}

use SlideshowOutcome::*;

const BLACK: [u8; 4] = [0, 0, 0, 255];
const WHITE: [u8; 4] = [255; 4];
const PANEL: [u8; 4] = [12, 16, 24, 255];
const MUTED: [u8; 4] = [150, 158, 172, 255];
const ACCENT: [u8; 4] = [174, 61, 30, 255];

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// An opaque RGBA frame.
#[derive(Clone)]
struct Shot {
    w: u32,
    h: u32,
    rgba: Vec<u8>,
}

/// (session, deck epoch, slide, width, height)
type NextKey = (u64, u64, u32, u32, u32);

/// (session, deck epoch, scene generation, slide, build step, marks, cols, rows, transition step)
type HalfKey = (u64, u64, u64, u32, usize, u64, u16, u16, Option<u16>);

/// What the painters keep between frames. Painting only sees the frame view.
#[derive(Default)]
struct Frames {
    /// The last slide frame painted, and the one a running transition leaves.
    last: Option<Shot>,
    from: Option<Shot>,
    half: Option<(HalfKey, Vec<Line<'static>>)>,
    /// The next slide's preview, keyed by (session, deck epoch, slide, width, height).
    next: Option<(NextKey, Shot)>,
    /// The presenter clock's second last painted.
    clock: Option<u64>,
}

thread_local! {
    static FRAMES: RefCell<Frames> = RefCell::default();
}

/// Release cached slideshow frames when leaving playback or resetting a session.
pub(super) fn clear_frames() {
    FRAMES.with_borrow_mut(|f| *f = Frames::default());
}

/// Slide indices the show visits: the custom show's slides, or every visible slide.
pub fn deck_slide_order(deck: &PptxDeck, show: &SlideshowState) -> Vec<usize> {
    let slides = deck.slides();
    match &show.custom_show_slides {
        Some(ids) => ids
            .iter()
            .filter_map(|id| slides.iter().position(|s| s.slide_id == *id && !s.hidden))
            .collect(),
        None => (0..slides.len()).filter(|&i| !slides[i].hidden).collect(),
    }
}

/// Each effect's click group and its start and end in ms after that group began.
fn schedule(anims: &[AnimationNode]) -> Vec<(usize, u64, u64)> {
    let (mut step, mut prev_start, mut group_end) = (0, 0, 0);
    anims
        .iter()
        .map(|a| {
            let base = match a.trigger {
                AnimationTrigger::OnClick => {
                    step += 1;
                    group_end = 0;
                    0
                }
                AnimationTrigger::WithPrev => prev_start,
                AnimationTrigger::AfterPrev => group_end,
            };
            let start = base + u64::from(a.delay_ms);
            let end = start + u64::from(a.duration_ms);
            prev_start = start;
            group_end = group_end.max(end);
            (step, start, end)
        })
        .collect()
}

/// Click groups on a slide: each OnClick effect starts one.
pub fn build_steps(anims: &[AnimationNode]) -> usize {
    anims
        .iter()
        .filter(|a| a.trigger == AnimationTrigger::OnClick)
        .count()
}

fn started((step, start, _): (usize, u64, u64), build_step: usize, elapsed: u64) -> bool {
    step < build_step || (step == build_step && start <= elapsed)
}

/// Shapes the builds hide at click group `build_step`, `elapsed_ms` after it began:
/// an entrance target until its effect starts, an exit target once its effect starts.
pub fn hidden_for_build(
    anims: &[AnimationNode],
    build_step: usize,
    elapsed_ms: u64,
) -> BTreeSet<u32> {
    let mut hidden = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for (a, at) in anims.iter().zip(schedule(anims)) {
        let first = seen.insert(a.target_shape_id);
        match (&a.class, started(at, build_step, elapsed_ms)) {
            (AnimationClass::Entrance, true) => {
                hidden.remove(&a.target_shape_id);
            }
            (AnimationClass::Exit, true) => {
                hidden.insert(a.target_shape_id);
            }
            (AnimationClass::Entrance, false) if first => {
                hidden.insert(a.target_shape_id);
            }
            _ => {}
        }
    }
    hidden
}

/// Targets of the emphasis and motion effects playing at that moment.
fn emphasized(anims: &[AnimationNode], build_step: usize, elapsed: u64) -> Vec<u32> {
    anims
        .iter()
        .zip(schedule(anims))
        .filter(|(a, (step, start, end))| {
            matches!(
                a.class,
                AnimationClass::Emphasis | AnimationClass::MotionPath
            ) && *step == build_step
                && (*start..*end).contains(&elapsed)
        })
        .map(|(a, _)| a.target_shape_id)
        .collect()
}

/// The next effect start or end in the click group after `elapsed_ms`.
pub fn next_build_due(anims: &[AnimationNode], build_step: usize, elapsed_ms: u64) -> Option<u64> {
    schedule(anims)
        .into_iter()
        .filter(|at| at.0 == build_step)
        .flat_map(|(_, start, end)| [start, end])
        .filter(|&t| t > elapsed_ms)
        .min()
}

/// Shapes the builds hide on the shown slide right now.
pub(super) fn build_hidden(view: &StudioFrameView<'_>) -> BTreeSet<u32> {
    let Some(show) = &view.ui.slideshow else {
        return BTreeSet::new();
    };
    let elapsed = show.slide_entered_at.elapsed().as_millis() as u64;
    hidden_for_build(view.active_animations, show.build_step, elapsed)
}

fn animations(app: &mut StudioApp) -> Vec<AnimationNode> {
    app.prepare_active_slide();
    app.active_slide
        .as_ref()
        .map(|c| c.animations.clone())
        .unwrap_or_default()
}

/// Wake for the next effect boundary; always strictly after `now` or never.
fn reschedule(show: &mut SlideshowState, anims: &[AnimationNode], now: Instant) {
    let elapsed = now
        .saturating_duration_since(show.slide_entered_at)
        .as_millis() as u64;
    show.anim_due =
        next_build_due(anims, show.build_step, elapsed).map(|t| show.slide_entered_at + ms(t));
}

fn shown_ms(show: &SlideshowState, now: Instant) -> u64 {
    let running = if show.timer_paused {
        0
    } else {
        let since = show.timer_resumed_at.unwrap_or(show.started_at);
        now.saturating_duration_since(since).as_millis() as u64
    };
    show.timer_accum_ms + running
}

fn toggle_timer(show: &mut SlideshowState, now: Instant) {
    if show.timer_paused {
        show.timer_resumed_at = Some(now);
    } else {
        show.timer_accum_ms = shown_ms(show, now);
        show.timer_resumed_at = None;
    }
    show.timer_paused = !show.timer_paused;
}

fn reset_timer(show: &mut SlideshowState, now: Instant) {
    show.timer_accum_ms = 0;
    show.timer_resumed_at = Some(now);
}

/// Start the shown slide: its transition, timings and first click group.
fn enter_slide(app: &mut StudioApp, now: Instant) {
    let spec = app
        .current_slide_id()
        .and_then(|id| app.session.deck().slide_transition(id).ok().flatten());
    let anims = animations(app);
    let Some(show) = &mut app.ui.slideshow else {
        return;
    };
    let animated = spec
        .as_ref()
        .filter(|t| !matches!(t.kind.as_str(), "" | "none" | "cut"));
    if animated.is_some() {
        FRAMES.with_borrow_mut(|f| f.from = f.last.clone());
    }
    show.transition_kind = animated.map(|t| t.kind.clone());
    show.transition_dir = animated.and_then(|t| t.direction.clone());
    // Nonzero also marks the slide as entered; see `tick`.
    show.transition_dur_ms = animated.and_then(|t| t.duration_ms).unwrap_or(450).max(1);
    show.transition_started = animated.map(|_| now);
    show.slide_entered_at = now;
    show.advance_ms = spec.as_ref().and_then(|t| t.advance_ms);
    show.advance_on_click = spec
        .as_ref()
        .and_then(|t| t.advance_on_click)
        .unwrap_or(true);
    show.build_step = 0;
    show.notes_scroll = 0;
    show.overlay_dirty = true;
    reschedule(show, &anims, now);
}

/// Advance transitions, builds and timings due by `now`. Never leaves a wake-up in the past.
pub fn tick(app: &mut StudioApp, now: Instant) -> SlideshowOutcome {
    let Some(show) = &app.ui.slideshow else {
        return Ignored;
    };
    if show.transition_dur_ms == 0 {
        // `start_slideshow` leaves its first slide unentered.
        let order = deck_slide_order(app.session.deck(), show);
        let first = order
            .first()
            .copied()
            .filter(|_| show.custom_show_slides.is_some() && !order.contains(&show.slide_index));
        FRAMES.with_borrow_mut(|f| f.last = None);
        if !first.is_some_and(|i| go(app, i + 1, now)) {
            enter_slide(app, now);
        }
        return RedrawBase;
    }
    let Some(show) = &mut app.ui.slideshow else {
        return Ignored;
    };
    let mut outcome = Ignored;
    if let Some(t) = show.transition_started {
        if now.saturating_duration_since(t) >= ms(show.transition_dur_ms.into()) {
            show.transition_started = None;
            FRAMES.with_borrow_mut(|f| f.from = None);
        }
        outcome = RedrawBase;
    }
    let held = show.blackout || show.whiteout || show.grid_open || show.help_open;
    let advance = !(held || show.timer_paused)
        && show
            .advance_ms
            .is_some_and(|d| now >= show.slide_entered_at + ms(d.into()));
    let builds = show.anim_due.is_some_and(|due| due <= now);
    let clock = show.presenter_hud
        && !held
        && FRAMES.with_borrow(|f| f.clock) != Some(shown_ms(show, now) / 1000);
    if builds {
        let anims = animations(app);
        if let Some(show) = &mut app.ui.slideshow {
            reschedule(show, &anims, now);
        }
        outcome = RedrawBase;
    }
    if advance {
        if !step(app, 1, now) {
            if let Some(show) = &mut app.ui.slideshow {
                show.advance_ms = None;
            }
        }
        outcome = RedrawBase;
    }
    if outcome == Ignored && clock {
        if let Some(show) = &mut app.ui.slideshow {
            return overlay_changed(show);
        }
    }
    outcome
}

pub fn advance_slide(app: &mut StudioApp, delta: isize) -> bool {
    step(app, delta, Instant::now())
}

/// Move by click groups first, then by slides in show order.
fn step(app: &mut StudioApp, delta: isize, now: Instant) -> bool {
    let Some(show) = &app.ui.slideshow else {
        return false;
    };
    let (index, build) = (show.slide_index, show.build_step);
    if index >= app.session.deck().slides().len() {
        return false;
    }
    let anims = animations(app);
    if (delta == 1 && build < build_steps(&anims)) || (delta == -1 && build > 0) {
        let Some(show) = &mut app.ui.slideshow else {
            return false;
        };
        show.build_step = build.saturating_add_signed(delta);
        show.slide_entered_at = now;
        show.overlay_dirty = true;
        reschedule(show, &anims, now);
        return true;
    }
    let Some(show) = &app.ui.slideshow else {
        return false;
    };
    let order = deck_slide_order(app.session.deck(), show);
    let Some(skip) = delta.unsigned_abs().checked_sub(1) else {
        return false;
    };
    let target = match order.iter().position(|&i| i == index) {
        Some(pos) if delta > 0 => order.get(pos + 1 + skip),
        Some(pos) => pos.checked_sub(1 + skip).and_then(|p| order.get(p)),
        None if delta > 0 => order.iter().filter(|&&i| i > index).nth(skip),
        None => order.iter().rev().filter(|&&i| i < index).nth(skip),
    };
    let Some(&target) = target else { return false };
    if !go(app, target + 1, now) {
        return false;
    }
    if delta < 0 {
        // Stepping back lands on a fully built slide.
        let anims = animations(app);
        if let Some(show) = &mut app.ui.slideshow {
            show.build_step = build_steps(&anims);
            reschedule(show, &anims, now);
        }
    }
    true
}

fn edge(app: &mut StudioApp, last: bool, now: Instant) -> bool {
    let Some(show) = &app.ui.slideshow else {
        return false;
    };
    let order = deck_slide_order(app.session.deck(), show);
    let target = if last { order.last() } else { order.first() };
    target.is_some_and(|&i| go(app, i + 1, now))
}

pub fn jump_to_slide_number(app: &mut StudioApp, one_based: usize) -> bool {
    go(app, one_based, Instant::now())
}

fn go(app: &mut StudioApp, one_based: usize, now: Instant) -> bool {
    let Some(show) = &mut app.ui.slideshow else {
        return false;
    };
    if !(1..=app.session.deck().slides().len()).contains(&one_based) {
        return false;
    }
    show.jump_digits.clear();
    show.laser_trail.clear();
    if matches!(app.ui.edit_mode, super::EditMode::InlineText { .. }) {
        // A live draft belongs to the editor's original slide.
        show.slide_index = one_based - 1;
        show.overlay_dirty = true;
    } else {
        app.select_slide_by_index(one_based - 1);
    }
    enter_slide(app, now);
    true
}

fn moved(changed: bool) -> SlideshowOutcome {
    if changed {
        RedrawBase
    } else {
        Handled
    }
}

fn overlay_changed(show: &mut SlideshowState) -> SlideshowOutcome {
    show.overlay_dirty = true;
    RedrawOverlay
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Pixel,
    /// Columns by half rows, letterboxed into half blocks.
    Half,
    /// Cells, with the slide in a bordered card.
    Text,
}

/// The show's screen in drawing units: pixels, half-block pixels or cells.
#[derive(Clone, Copy)]
struct Units {
    w: f32,
    h: f32,
    /// Font size in units.
    px: f32,
    cell: (u16, u16),
    mode: Mode,
    page: (f32, f32),
}

impl Units {
    /// `area` is in cells, or in pixels for `Mode::Pixel`.
    fn new(view: &StudioFrameView<'_>, w: u32, h: u32, mode: Mode) -> Self {
        Self::with(view.deck, w, h, view.cell_px, mode)
    }

    fn of_app(app: &StudioApp, area: Rect) -> Self {
        let mode = if app.text_ui {
            Mode::Text
        } else if app.protocol == TerminalImageProtocol::Halfblock {
            Mode::Half
        } else {
            Mode::Pixel
        };
        let cell = app.ui.last_cell_px;
        let (w, h) = (u32::from(area.width), u32::from(area.height));
        let (w, h) = match mode {
            Mode::Pixel => (w * u32::from(cell.0), h * u32::from(cell.1)),
            _ => (w, h),
        };
        Self::with(app.session.deck(), w, h, cell, mode)
    }

    fn with(deck: &PptxDeck, w: u32, h: u32, cell: (u16, u16), mode: Mode) -> Self {
        let size = &deck.summary().slide_size;
        let (w, h, cell) = match mode {
            Mode::Half => (w as f32, h as f32 * 2., (1, 2)),
            _ => (w as f32, h as f32, cell),
        };
        let px = match mode {
            Mode::Pixel => ui_font_px(cell, UiFontRole::Secondary, h as i32).max(1) as f32,
            Mode::Half => 2.,
            Mode::Text => 1.,
        };
        Self {
            w,
            h,
            px,
            cell,
            mode,
            page: (size.cx_emu as f32, size.cy_emu as f32),
        }
    }

    fn bar(&self) -> f32 {
        let bar = if self.mode == Mode::Pixel {
            self.px * 2.
        } else {
            self.px
        };
        bar.min(self.h)
    }

    /// The current slide, next slide, notes and status bar panes.
    fn panes(&self, presenter: bool) -> [[f32; 4]; 4] {
        let bar = self.bar();
        let status = [0., self.h - bar, self.w, bar];
        if !presenter {
            return [[0., 0., self.w, self.h], [0.; 4], [0.; 4], status];
        }
        let body = self.h - bar;
        let left = (self.w * 0.62).round();
        let top = (body * 0.36 / self.px).round() * self.px;
        let right = self.w - left;
        [
            [0., 0., left, body],
            [left, 0., right, top],
            [left, top, right, body - top],
            status,
        ]
    }

    /// Where the slide itself sits in `pane`.
    fn slide(&self, pane: [f32; 4]) -> [f32; 4] {
        if self.mode != Mode::Text {
            return fit(pane, self.page.0, self.page.1);
        }
        let r = super::text_ui::stage(to_rect(pane), self.page.0, self.page.1, self.cell);
        let r = r.inner(Margin::new(1, 1));
        [r.x, r.y, r.width, r.height].map(f32::from)
    }

    /// Cells covering `r` in the text views.
    fn cells(&self, [x, y, w, h]: [f32; 4]) -> Rect {
        let s = if self.mode == Mode::Half { 0.5 } else { 1. };
        to_rect([x, y * s, w, h * s])
    }

    /// Pause and reset at the right end of the status bar.
    fn timer_buttons(&self, [x, y, w, h]: [f32; 4]) -> [[f32; 4]; 2] {
        let b = if self.mode == Mode::Pixel {
            h * 1.5
        } else {
            3.
        };
        [[x + w - 2. * b, y, b, h], [x + w - b, y, b, h]]
    }

    /// Columns and cards of the slide grid above the status bar.
    fn grid(&self, n: usize) -> (usize, Vec<[f32; 4]>) {
        let n = n.max(1);
        let (w, h) = (self.w, (self.h - self.bar()).max(1.));
        let ratio = self.page.0 / self.page.1
            * match self.mode {
                Mode::Text => f32::from(self.cell.1) / f32::from(self.cell.0.max(1)),
                _ => 1.,
            };
        let cols = ((n as f32 * w / (h * ratio)).sqrt().ceil() as usize).clamp(1, n);
        let (cw, ch) = (w / cols as f32, h / n.div_ceil(cols) as f32);
        let gap = if self.mode == Mode::Pixel {
            (cw.min(ch) * 0.04).max(2.)
        } else {
            0.
        };
        let cards = (0..n)
            .map(|i| {
                let (c, r) = ((i % cols) as f32, (i / cols) as f32);
                [c * cw + gap, r * ch + gap, cw - 2. * gap, ch - 2. * gap]
            })
            .collect();
        (cols, cards)
    }

    fn point(&self, area: Rect, m: &MouseEvent) -> [f32; 2] {
        let (cw, ch) = match self.mode {
            Mode::Pixel => (f32::from(self.cell.0), f32::from(self.cell.1)),
            Mode::Half => (1., 2.),
            Mode::Text => (1., 1.),
        };
        [
            (f32::from(m.column.saturating_sub(area.x)) + 0.5) * cw,
            (f32::from(m.row.saturating_sub(area.y)) + 0.5) * ch,
        ]
    }

    /// Notes wrapped to the notes pane.
    fn notes(&self, notes: &str, pane: [f32; 4]) -> Vec<String> {
        let cols = match self.mode {
            Mode::Pixel => (pane[2] - self.px) / (self.px * 0.5),
            _ => pane[2] - 2.,
        };
        wrap_plain_text(&sanitize_terminal_text(notes), cols.max(1.) as usize)
    }
}

fn to_rect([x, y, w, h]: [f32; 4]) -> Rect {
    let (x0, y0) = (x.round().max(0.), y.round().max(0.));
    let (x1, y1) = ((x + w).round().max(x0), (y + h).round().max(y0));
    Rect::new(x0 as u16, y0 as u16, (x1 - x0) as u16, (y1 - y0) as u16)
}

fn offset(r: Rect, area: Rect) -> Rect {
    Rect {
        x: r.x + area.x,
        y: r.y + area.y,
        ..r
    }
}

fn inside([x, y, w, h]: [f32; 4], [px, py]: [f32; 2]) -> bool {
    px >= x && py >= y && px < x + w && py < y + h
}

fn norm(r: [f32; 4], p: [f32; 2]) -> Option<[f32; 2]> {
    inside(r, p).then(|| [(p[0] - r[0]) / r[2], (p[1] - r[1]) / r[3]])
}

fn next_index(deck: &PptxDeck, show: &SlideshowState) -> Option<usize> {
    let order = deck_slide_order(deck, show);
    match order.iter().position(|&i| i == show.slide_index) {
        Some(pos) => order.get(pos + 1).copied(),
        None => order.into_iter().find(|&i| i > show.slide_index),
    }
}

fn scroll_notes(app: &mut StudioApp, units: &Units, down: bool) -> SlideshowOutcome {
    let notes = app.active_notes_text();
    let Some(show) = &mut app.ui.slideshow else {
        return Ignored;
    };
    let max = units
        .notes(&notes, units.panes(true)[2])
        .len()
        .saturating_sub(1);
    show.notes_scroll = if down {
        (show.notes_scroll + 1).min(max)
    } else {
        show.notes_scroll.saturating_sub(1)
    };
    overlay_changed(show)
}

pub fn handle_slideshow_key(app: &mut StudioApp, key: KeyEvent) -> SlideshowOutcome {
    use KeyCode::*;
    if app.ui.slideshow.is_none() || !is_actionable_key(key) {
        return Ignored;
    }
    let now = Instant::now();
    let units = Units::of_app(app, app.layout.canvas);
    let slide_id = app.current_slide_id();
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let Some(show) = &mut app.ui.slideshow else {
        return Ignored;
    };
    if show.help_open && matches!(key.code, Esc | Char('?')) {
        show.help_open = false;
        return overlay_changed(show);
    }
    if show.grid_open {
        return grid_key(app, key.code, &units, now);
    }
    match key.code {
        Char(d @ '0'..='9') => {
            if show.jump_digits.len() < 4 {
                show.jump_digits.push(d);
                return overlay_changed(show);
            }
            Handled
        }
        Backspace if !show.jump_digits.is_empty() => {
            show.jump_digits.pop();
            overlay_changed(show)
        }
        Enter if !show.jump_digits.is_empty() => {
            let n = show.jump_digits.parse().unwrap_or_default();
            show.jump_digits.clear();
            show.overlay_dirty = true;
            if go(app, n, now) {
                RedrawBase
            } else {
                RedrawOverlay
            }
        }
        Up | Down if alt => scroll_notes(app, &units, key.code == Down),
        Char(c @ ('[' | ']')) => scroll_notes(app, &units, c == ']'),
        Char(' ') | Right | Down | PageDown | Enter => moved(step(app, 1, now)),
        Left | Up | PageUp | Backspace => moved(step(app, -1, now)),
        Home | End => moved(edge(app, key.code == End, now)),
        Char(c @ ('b' | 'B' | 'w' | 'W')) => {
            let black = c.eq_ignore_ascii_case(&'b');
            show.blackout = black && !show.blackout;
            show.whiteout = !black && !show.whiteout;
            show.laser_trail.clear();
            show.overlay_dirty = true;
            RedrawBase
        }
        Char('l' | 'L') => {
            show.laser_on = !show.laser_on;
            show.laser_trail.clear();
            overlay_changed(show)
        }
        Char('p' | 'P' | 'h' | 'H') => {
            show.presenter_hud = !show.presenter_hud;
            overlay_changed(show)
        }
        Char('g' | 'G') => {
            show.grid_open = true;
            show.grid_selected = show.slide_index;
            overlay_changed(show)
        }
        Char('?') => {
            show.help_open = !show.help_open;
            overlay_changed(show)
        }
        Char('i' | 'I') => {
            show.ink_tool = match show.ink_tool {
                DrawTool::Select | DrawTool::Eraser => DrawTool::Pen,
                DrawTool::Pen => DrawTool::Highlighter,
                DrawTool::Highlighter => DrawTool::Select,
            };
            overlay_changed(show)
        }
        Char('c' | 'C') => {
            if let Some(id) = slide_id {
                show.ink_strokes.remove(&id);
            }
            overlay_changed(show)
        }
        Char('t' | 'T') => {
            toggle_timer(show, now);
            overlay_changed(show)
        }
        Char('r' | 'R') => {
            reset_timer(show, now);
            overlay_changed(show)
        }
        // Each Esc closes the topmost layer; a plain slide ends the show.
        Esc if !show.jump_digits.is_empty() => {
            show.jump_digits.clear();
            overlay_changed(show)
        }
        Esc if show.blackout || show.whiteout => {
            show.blackout = false;
            show.whiteout = false;
            show.overlay_dirty = true;
            RedrawBase
        }
        Esc if show.ink_tool != DrawTool::Select => {
            show.ink_tool = DrawTool::Select;
            overlay_changed(show)
        }
        Esc | Char('q' | 'Q') => {
            app.exit_slideshow();
            Exited
        }
        _ => Ignored,
    }
}

fn grid_key(app: &mut StudioApp, code: KeyCode, units: &Units, now: Instant) -> SlideshowOutcome {
    use KeyCode::*;
    let Some(show) = &mut app.ui.slideshow else {
        return Ignored;
    };
    let order = deck_slide_order(app.session.deck(), show);
    let last = order.len().saturating_sub(1);
    let cols = units.grid(order.len()).0;
    let pos = order
        .iter()
        .position(|&i| i == show.grid_selected)
        .unwrap_or(0);
    let pos = match code {
        Left => pos.saturating_sub(1),
        Right => (pos + 1).min(last),
        Up => pos.saturating_sub(cols),
        Down => (pos + cols).min(last),
        Home => 0,
        End => last,
        Enter | Char(' ') => {
            show.grid_open = false;
            show.overlay_dirty = true;
            return match order.get(pos) {
                Some(&i) if go(app, i + 1, now) => RedrawBase,
                _ => RedrawOverlay,
            };
        }
        Esc | Char('g' | 'G') => {
            show.grid_open = false;
            return overlay_changed(show);
        }
        _ => return Ignored,
    };
    if let Some(&i) = order.get(pos) {
        show.grid_selected = i;
    }
    overlay_changed(show)
}

fn link_at(app: &mut StudioApp, [u, v]: [f32; 2]) -> Option<HyperlinkAction> {
    let id = app.current_slide_id()?;
    let scene = app.ensure_scene(id).ok()?;
    let (x, y) = (u * scene.width_pt, v * scene.height_pt);
    scene.links.iter().rev().find_map(|link| {
        let [a, b, c, d, tx, ty] = link.transform;
        let mut point = tiny_skia::Point::from_xy(x, y);
        tiny_skia::Transform::from_row(a, b, c, d, tx, ty)
            .invert()?
            .map_point(&mut point);
        let [left, top, w, h] = link.rect_pt;
        ((left..=left + w).contains(&point.x) && (top..=top + h).contains(&point.y))
            .then(|| link.target.clone())
    })
}

fn follow(app: &mut StudioApp, link: HyperlinkAction, now: Instant) -> SlideshowOutcome {
    match link {
        HyperlinkAction::SlideJump {
            target_slide_id, ..
        } => {
            let slides = app.session.deck().slides();
            let index = slides.iter().position(|s| s.slide_id == target_slide_id);
            moved(index.is_some_and(|i| go(app, i + 1, now)))
        }
        HyperlinkAction::External(url) => {
            if let Err(e) = bitefoundry_runtime::desktop::open_external_url(&url) {
                app.toasts.error(e.to_string());
            }
            Handled
        }
        HyperlinkAction::Builtin(action) => match action.rsplit('=').next().unwrap_or_default() {
            "nextslide" => moved(step(app, 1, now)),
            "previousslide" => moved(step(app, -1, now)),
            "firstslide" => moved(edge(app, false, now)),
            "lastslide" => moved(edge(app, true, now)),
            "endshow" => {
                app.exit_slideshow();
                Exited
            }
            _ => Handled,
        },
    }
}

fn laser(show: &mut SlideshowState, point: Option<[f32; 2]>) -> SlideshowOutcome {
    let Some(point) = point else {
        if show.laser_trail.is_empty() {
            return Ignored;
        }
        show.laser_trail.clear();
        return overlay_changed(show);
    };
    let trail = &mut show.laser_trail;
    if trail.len() == 24 {
        trail.remove(0);
    }
    for (_, alpha) in trail.iter_mut() {
        *alpha *= 0.88;
    }
    trail.push((point, 1.));
    overlay_changed(show)
}

/// Ink width is in pixels on a 540 px tall slide.
fn new_stroke(tool: DrawTool, point: [f32; 2]) -> InkAnnotStroke {
    let (color, width_px) = if tool == DrawTool::Highlighter {
        ([255, 214, 0, 110], 14.)
    } else {
        ([228, 32, 32, 255], 3.)
    };
    InkAnnotStroke {
        points_norm: vec![point],
        color,
        width_px,
    }
}

pub fn handle_slideshow_mouse(
    app: &mut StudioApp,
    mouse: MouseEvent,
    area: Rect,
) -> SlideshowOutcome {
    use MouseEventKind::*;
    let now = Instant::now();
    let units = Units::of_app(app, area);
    let slide_id = app.current_slide_id();
    let Some(show) = &mut app.ui.slideshow else {
        return Ignored;
    };
    if show.laser_on && matches!(mouse.kind, Up(_)) {
        show.laser_trail.clear();
        return overlay_changed(show);
    }
    if !area.contains((mouse.column, mouse.row).into()) {
        return Ignored;
    }
    let p = units.point(area, &mouse);
    let [pane, _, notes, bar] = units.panes(show.presenter_hud);
    let uv = norm(units.slide(pane), p);
    if show.grid_open {
        if mouse.kind != Down(MouseButton::Left) {
            return Ignored;
        }
        let order = deck_slide_order(app.session.deck(), show);
        let Some(i) = units.grid(order.len()).1.iter().position(|&c| inside(c, p)) else {
            return Ignored;
        };
        show.grid_open = false;
        show.overlay_dirty = true;
        return match order.get(i) {
            Some(&index) if go(app, index + 1, now) => RedrawBase,
            _ => RedrawOverlay,
        };
    }
    let blank = show.blackout || show.whiteout;
    let inking = matches!(show.ink_tool, DrawTool::Pen | DrawTool::Highlighter) && !blank;
    match mouse.kind {
        ScrollUp | ScrollDown if show.presenter_hud && inside(notes, p) => {
            scroll_notes(app, &units, mouse.kind == ScrollDown)
        }
        ScrollDown => moved(step(app, 1, now)),
        ScrollUp => moved(step(app, -1, now)),
        Down(MouseButton::Left) if show.presenter_hud && inside(bar, p) => {
            let [pause, reset] = units.timer_buttons(bar);
            if inside(pause, p) {
                toggle_timer(show, now);
            } else if inside(reset, p) {
                reset_timer(show, now);
            } else {
                return Ignored;
            }
            overlay_changed(show)
        }
        Down(MouseButton::Left) | Drag(MouseButton::Left) if inking => {
            let (Some(id), Some(point)) = (slide_id, uv) else {
                return Ignored;
            };
            let tool = show.ink_tool;
            let strokes = show.ink_strokes.entry(id).or_default();
            match strokes.last_mut() {
                Some(stroke) if mouse.kind != Down(MouseButton::Left) => {
                    stroke.points_norm.push(point)
                }
                _ => strokes.push(new_stroke(tool, point)),
            }
            overlay_changed(show)
        }
        Down(MouseButton::Left) if show.presenter_hud && inside(notes, p) => Handled,
        Down(MouseButton::Left) => {
            let (laser_on, on_click) = (show.laser_on, show.advance_on_click);
            if !blank {
                if let Some(link) = uv.and_then(|uv| link_at(app, uv)) {
                    return follow(app, link, now);
                }
            }
            if laser_on {
                return match &mut app.ui.slideshow {
                    Some(show) if !blank => laser(show, uv),
                    _ => Ignored,
                };
            }
            if on_click {
                moved(step(app, 1, now))
            } else {
                Handled
            }
        }
        Down(MouseButton::Right) => moved(step(app, -1, now)),
        Moved | Drag(_) if show.laser_on && !blank => laser(show, uv),
        _ => Ignored,
    }
}

pub fn slideshow_regions(area: Rect, palette: StudioPalette) -> [RegionSpec; 5] {
    std::array::from_fn(|slot| RegionSpec {
        rect: if slot == SLOT_CANVAS {
            area
        } else {
            Rect::ZERO
        },
        background: if slot == SLOT_CANVAS {
            BLACK
        } else {
            palette.chrome_bg
        },
        kitty_base: SLOT_KITTY_BASES[slot],
    })
}

fn blank_color(view: &StudioFrameView<'_>) -> Option<[u8; 4]> {
    let show = view.ui.slideshow.as_ref()?;
    if show.blackout {
        Some(BLACK)
    } else if show.whiteout {
        Some(WHITE)
    } else {
        None
    }
}

/// The largest `w` by `h` rectangle centered in `area`.
fn fit([x, y, aw, ah]: [f32; 4], w: f32, h: f32) -> [f32; 4] {
    if !(w > 0. && h > 0.) {
        return [0.; 4];
    }
    let scale = (aw / w).min(ah / h);
    let (w, h) = (w * scale, h * scale);
    [x + (aw - w) / 2., y + (ah - h) / 2., w, h]
}

// Surface coordinates are local. The half-block surface has one pixel per column.
fn fitted(surf: &PixelSurface<'_>, w: f32, h: f32) -> [f32; 4] {
    fit([0., 0., surf.width() as f32, surf.height() as f32], w, h)
}

/// The slide on opaque black at `dst` of a `w` by `h` frame, with builds still to come hidden.
#[expect(
    clippy::too_many_arguments,
    reason = "Renders with caller-owned font and media resources"
)]
fn render_slide(
    view: &StudioFrameView<'_>,
    scene: &SlideScene,
    media: &mut MediaCache,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    w: u32,
    h: u32,
    dst: [f32; 4],
) -> Vec<u8> {
    let mut rgba = vec![0; w as usize * h as usize * 4];
    let hidden = build_hidden(view);
    let key = super::chrome::studio_media_key(view.session_id, view.media_epoch);
    let mut surf = PixelSurface::new(&mut rgba, w, h);
    surf.clear(BLACK);
    render_scene_to_surface_filtered(
        scene, view.deck, key, media, fonts, swash, &mut surf, dst, &hidden,
    );
    rgba
}

/// How far a running transition is, from 0 to 1.
fn progress(view: &StudioFrameView<'_>) -> Option<f32> {
    let show = view.ui.slideshow.as_ref()?;
    let t = show.transition_started?.elapsed().as_secs_f32() * 1000.
        / show.transition_dur_ms.max(1) as f32;
    (t < 1.).then_some(t)
}

/// Mix the frame the transition leaves into `cur`.
fn transition(view: &StudioFrameView<'_>, cur: &mut [u8], w: u32, h: u32, t: f32) {
    let Some(show) = &view.ui.slideshow else {
        return;
    };
    let kind = show.transition_kind.as_deref().unwrap_or("fade");
    let dir = show.transition_dir.as_deref().unwrap_or("l");
    FRAMES.with_borrow(|f| {
        let from = f.from.as_ref().filter(|s| s.w == w && s.h == h);
        blend(cur, from.map(|s| s.rgba.as_slice()), w, h, t, kind, dir);
    });
}

/// Push slides along `dir`, wipe across a seam moving along it, or cross-fade.
/// A missing outgoing frame is black.
fn blend(cur: &mut [u8], from: Option<&[u8]>, w: u32, h: u32, t: f32, kind: &str, dir: &str) {
    let next = cur.to_vec();
    let (w, h) = (i64::from(w), i64::from(h));
    let at = |buf: Option<&[u8]>, x: i64, y: i64| match buf {
        Some(b) if (0..w).contains(&x) && (0..h).contains(&y) => {
            let i = ((y * w + x) * 4) as usize;
            [b[i], b[i + 1], b[i + 2], 255]
        }
        _ => BLACK,
    };
    let (dx, dy) = match dir {
        "r" => (1, 0),
        "u" => (0, -1),
        "d" => (0, 1),
        _ => (-1, 0),
    };
    let (ox, oy) = ((dx * w) as f32, (dy * h) as f32);
    for y in 0..h {
        for x in 0..w {
            let pixel = match kind {
                "push" => {
                    let (nx, ny) = (x + (ox * (1. - t)) as i64, y + (oy * (1. - t)) as i64);
                    if (0..w).contains(&nx) && (0..h).contains(&ny) {
                        at(Some(&next), nx, ny)
                    } else {
                        at(from, x - (ox * t) as i64, y - (oy * t) as i64)
                    }
                }
                "wipe" => {
                    let along = match (dx, dy) {
                        (-1, _) => (w - x) as f32 / w as f32,
                        (1, _) => (x + 1) as f32 / w as f32,
                        (_, -1) => (h - y) as f32 / h as f32,
                        _ => (y + 1) as f32 / h as f32,
                    };
                    at(if along <= t { Some(&next) } else { from }, x, y)
                }
                _ => {
                    let (a, b) = (at(from, x, y), at(Some(&next), x, y));
                    std::array::from_fn(|c| {
                        (f32::from(a[c]) * (1. - t) + f32::from(b[c]) * t) as u8
                    })
                }
            };
            let i = ((y * w + x) * 4) as usize;
            cur[i..i + 4].copy_from_slice(&pixel);
        }
    }
}

pub fn paint_slideshow_base(
    view: &StudioFrameView<'_>,
    scene: &SlideScene,
    media: &mut MediaCache,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    surf: &mut PixelSurface<'_>,
) {
    if let Some(color) = blank_color(view) {
        surf.clear(color);
        return;
    }
    let (w, h) = (surf.width(), surf.height());
    let dst = fitted(surf, scene.width_pt, scene.height_pt);
    let mut rgba = render_slide(view, scene, media, fonts, swash, w, h, dst);
    if let Some(t) = progress(view) {
        transition(view, &mut rgba, w, h, t);
    }
    if let Some(pixmap) = tiny_skia::PixmapRef::from_bytes(&rgba, w, h) {
        surf.draw_pixmap(
            pixmap,
            tiny_skia::Transform::identity(),
            tiny_skia::FilterQuality::Nearest,
            1.,
            None,
        );
    }
    FRAMES.with_borrow_mut(|f| f.last = Some(Shot { w, h, rgba }));
}

/// Paint `src` of `shot` scaled into `dst`.
fn blit(surf: &mut PixelSurface<'_>, shot: &Shot, src: [f32; 4], dst: [f32; 4]) {
    let pixmap = tiny_skia::PixmapRef::from_bytes(&shot.rgba, shot.w, shot.h);
    let rect = tiny_skia::Rect::from_xywh(dst[0], dst[1], dst[2], dst[3]);
    let (Some(pixmap), Some(rect)) = (pixmap, rect) else {
        return;
    };
    if !(src[2] > 0. && src[3] > 0.) {
        return;
    }
    let (sx, sy) = (dst[2] / src[2], dst[3] / src[3]);
    let paint = tiny_skia::Paint {
        shader: tiny_skia::Pattern::new(
            pixmap,
            tiny_skia::SpreadMode::Pad,
            tiny_skia::FilterQuality::Bilinear,
            1.,
            tiny_skia::Transform::from_row(
                sx,
                0.,
                0.,
                sy,
                dst[0] - src[0] * sx,
                dst[1] - src[1] * sy,
            ),
        ),
        ..Default::default()
    };
    surf.fill_path_transformed(
        &tiny_skia::PathBuilder::from_rect(rect),
        &paint,
        tiny_skia::FillRule::Winding,
        tiny_skia::Transform::identity(),
        None,
    );
}

/// The next slide rendered at `w` by `h`, built once per deck change.
fn with_next<R>(
    view: &StudioFrameView<'_>,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    slide_id: u32,
    w: u32,
    h: u32,
    f: impl FnOnce(&Shot) -> R,
) -> Option<R> {
    let (w, h) = (w.max(1), h.max(1));
    let key = (view.session_id, view.deck_epoch, slide_id, w, h);
    FRAMES.with_borrow_mut(|frames| {
        if frames.next.as_ref().map(|(k, _)| *k) != Some(key) {
            let scene = SlideScene::build(view.deck, slide_id, fonts).ok()?;
            let mut rgba = vec![0; w as usize * h as usize * 4];
            let mut surf = PixelSurface::new(&mut rgba, w, h);
            surf.clear(BLACK);
            let dst = fitted(&surf, scene.width_pt, scene.height_pt);
            let media_key = super::chrome::studio_media_key(view.session_id, view.media_epoch);
            render_scene_to_surface_filtered(
                &scene,
                view.deck,
                media_key,
                &mut MediaCache::new(),
                fonts,
                swash,
                &mut surf,
                dst,
                &BTreeSet::new(),
            );
            frames.next = Some((key, Shot { w, h, rgba }));
        }
        frames.next.as_ref().map(|(_, shot)| f(shot))
    })
}

fn paint_laser(show: &SlideshowState, surf: &mut PixelSurface<'_>, rect: [f32; 4]) -> bool {
    if !show.laser_on || show.laser_trail.is_empty() {
        return false;
    }
    let [x, y, w, h] = rect;
    let radius = (h / 120.).clamp(0.8, 8.);
    for &([u, v], alpha) in &show.laser_trail {
        let (x, y) = (x + u * w, y + v * h);
        surf.fill_circle(x, y, radius * 2.4, [255, 20, 20, (54. * alpha) as u8]);
        surf.fill_circle(x, y, radius, [255, 12, 12, (255. * alpha) as u8]);
        surf.fill_circle(x, y, radius * 0.4, [255, 225, 210, (220. * alpha) as u8]);
    }
    true
}

/// Ink and the playing emphasis effects over the slide at `rect`.
fn paint_marks(
    view: &StudioFrameView<'_>,
    show: &SlideshowState,
    surf: &mut PixelSurface<'_>,
    rect: [f32; 4],
) -> bool {
    let [x, y, w, h] = rect;
    let mut painted = false;
    let slide_id = view.deck.slides().get(show.slide_index).map(|s| s.slide_id);
    for stroke in slide_id
        .and_then(|id| show.ink_strokes.get(&id))
        .into_iter()
        .flatten()
    {
        let mut path = tiny_skia::PathBuilder::new();
        for (i, [u, v]) in stroke.points_norm.iter().enumerate() {
            let (px, py) = (x + u * w, y + v * h);
            if i == 0 {
                path.move_to(px, py);
                path.line_to(px + 0.01, py);
            } else {
                path.line_to(px, py);
            }
        }
        if let Some(path) = path.finish() {
            surf.stroke_path(&path, (stroke.width_px * h / 540.).max(1.), stroke.color);
            painted = true;
        }
    }
    let elapsed = show.slide_entered_at.elapsed().as_millis() as u64;
    let size = &view.deck.summary().slide_size;
    let (pw, ph) = (size.cx_emu as f32, size.cy_emu as f32);
    for id in emphasized(view.active_animations, show.build_step, elapsed) {
        let bounds = view
            .active_shapes
            .and_then(|shapes| shapes.iter().find(|s| s.id == id))
            .and_then(|s| s.effective_xfrm.or(s.raw_xfrm));
        let Some(t) = bounds else { continue };
        let r = [
            x + t.off_x as f32 / pw * w - 3.,
            y + t.off_y as f32 / ph * h - 3.,
            t.ext_cx as f32 / pw * w + 6.,
            t.ext_cy as f32 / ph * h + 6.,
        ];
        surf.stroke_rounded_rect(r, 4., 2., [255, 196, 0, 220]);
        painted = true;
    }
    painted
}

/// Shape one line of `text` for a row `h` tall. Returns the line width.
fn shape(fonts: &mut FontSystem, text: &str, px: f32, h: f32) -> (Buffer, f32) {
    let mut line = Buffer::new_empty(Metrics::new(px, h.max(px)));
    line.set_wrap(Wrap::None);
    line.set_text(text, &Attrs::new(), Shaping::Advanced, None);
    line.shape_until_scroll(fonts, false);
    let width = line.layout_runs().next().map_or(0., |r| r.line_w);
    (line, width)
}

/// One line of `text` from the left of `rect`, clipped to it. Returns its width.
fn label(
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    surf: &mut PixelSurface<'_>,
    text: &str,
    rect: [f32; 4],
    px: f32,
    color: [u8; 4],
) -> f32 {
    let [x, y, w, h] = rect;
    if px <= 0. || w <= 0. || h <= 0. {
        return 0.;
    }
    let (mut line, width) = shape(fonts, text, px, h);
    let [r, g, b, a] = color;
    line.draw(fonts, swash, Ink::rgba(r, g, b, a), |gx, gy, _, _, c| {
        let (px, py) = (x + gx as f32, y + gy as f32);
        if px >= x.max(0.) && py >= y.max(0.) && px < x + w && py < y + h {
            surf.blend_mask(px as u32, py as u32, color, c.a());
        }
    });
    width
}

/// A filled pill with `text`, its left edge at `x`. Returns its width.
fn pill(
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    surf: &mut PixelSurface<'_>,
    text: &str,
    x: f32,
    [_, y, _, h]: [f32; 4],
    px: f32,
) -> f32 {
    let width = shape(fonts, text, px, h).1;
    surf.fill_rounded_rect(
        [x - px * 0.5, y + h * 0.12, width + px, h * 0.76],
        px * 0.45,
        ACCENT,
    );
    label(fonts, swash, surf, text, [x, y, width + px, h], px, WHITE);
    width
}

fn hud(view: &StudioFrameView<'_>, show: &SlideshowState) -> (&'static str, String) {
    let slides = view.deck.slides();
    let untitled = if view.ui.ko {
        "(제목 없음)"
    } else {
        "(Untitled)"
    };
    let next = next_index(view.deck, show)
        .and_then(|i| slides.get(i))
        .map(|s| s.title.as_deref().unwrap_or(untitled))
        .unwrap_or("—");
    let secs = shown_ms(show, Instant::now()) / 1000;
    FRAMES.with_borrow_mut(|f| f.clock = Some(secs));
    let (warning, label, slide, paused) = if view.ui.ko {
        ("동일 화면", "다음", "슬라이드", " 일시 정지")
    } else {
        ("Same screen", "Next", "Slide", " PAUSED")
    };
    let title = truncate_width(&sanitize_terminal_inline(next), 24);
    let notes = truncate_width(&sanitize_terminal_inline(&view.active_notes), 64);
    (
        warning,
        format!(
            " {slide} {}/{}  {:02}:{:02}{}  {label} · {title}   {notes}",
            show.slide_index.saturating_add(1),
            slides.len(),
            secs / 60,
            secs % 60,
            if show.timer_paused { paused } else { "" },
        ),
    )
}

fn badge(show: &SlideshowState, ko: bool) -> String {
    let prompt = if ko {
        "슬라이드 이동"
    } else {
        "Go to slide"
    };
    format!(" {prompt}: {}_ ", show.jump_digits)
}

fn timer_labels(show: &SlideshowState) -> [&'static str; 2] {
    [if show.timer_paused { "▶" } else { "‖" }, "↺"]
}

fn help_rows(ko: bool) -> (&'static str, [(&'static str, &'static str); 11]) {
    if ko {
        (
            "슬라이드 쇼 단축키",
            [
                ("Space / → / ↓", "다음"),
                ("← / ↑", "이전"),
                ("B / W", "검은 화면 / 흰 화면"),
                ("L", "레이저 포인터"),
                ("I / C", "잉크 도구 / 잉크 지우기"),
                ("P", "발표자 보기"),
                ("T / R", "타이머 일시 정지 / 초기화"),
                ("G", "모든 슬라이드"),
                ("123 + Enter", "슬라이드로 이동"),
                ("[ / ]", "메모 스크롤"),
                ("Esc", "닫기 / 쇼 끝내기"),
            ],
        )
    } else {
        (
            "Slide show keys",
            [
                ("Space / → / ↓", "Next"),
                ("← / ↑", "Previous"),
                ("B / W", "Black / white screen"),
                ("L", "Laser pointer"),
                ("I / C", "Ink tool / clear ink"),
                ("P", "Presenter view"),
                ("T / R", "Pause / reset timer"),
                ("G", "All slides"),
                ("123 + Enter", "Go to slide"),
                ("[ / ]", "Scroll notes"),
                ("Esc", "Close / end show"),
            ],
        )
    }
}

fn slide_title<'a>(view: &'a StudioFrameView<'_>, index: usize) -> &'a str {
    view.deck
        .slides()
        .get(index)
        .and_then(|s| s.title.as_deref())
        .filter(|t| !t.trim().is_empty())
        .unwrap_or(if view.ui.ko {
            "(제목 없음)"
        } else {
            "(Untitled)"
        })
}

/// Paint on a fresh canvas overlay after reset_overlays, even for the final clear frame.
pub fn paint_slideshow_overlay(
    view: &StudioFrameView<'_>,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    surf: &mut PixelSurface<'_>,
) -> bool {
    let Some(show) = &view.ui.slideshow else {
        return false;
    };
    if blank_color(view).is_some() {
        return false;
    }
    let units = Units::new(view, surf.width(), surf.height(), Mode::Pixel);
    let px = units.px;
    let ko = view.ui.ko;
    if show.grid_open {
        surf.fill_rect([0., 0., units.w, units.h], PANEL);
        let order = deck_slide_order(view.deck, show);
        for (&i, &card) in order.iter().zip(&units.grid(order.len()).1) {
            let color = if i == show.grid_selected {
                ACCENT
            } else {
                [36, 42, 56, 255]
            };
            surf.fill_rounded_rect(card, px * 0.4, color);
            let [x, y, w, h] = card;
            let number = (i + 1).to_string();
            label(
                fonts,
                swash,
                surf,
                &number,
                [x + px * 0.6, y + px * 0.3, w - px, px * 1.6],
                px * 1.3,
                WHITE,
            );
            let title = sanitize_terminal_inline(slide_title(view, i));
            label(
                fonts,
                swash,
                surf,
                &title,
                [x + px * 0.6, y + h - px * 1.8, w - px * 1.2, px * 1.6],
                px,
                WHITE,
            );
        }
        return true;
    }
    let [pane, next, notes, bar] = units.panes(show.presenter_hud);
    let slide = units.slide(pane);
    let mut painted = false;
    if show.presenter_hud {
        surf.fill_rect([0., 0., units.w, units.h], PANEL);
        FRAMES.with_borrow(|f| {
            if let Some(last) = &f.last {
                let src = fit(
                    [0., 0., last.w as f32, last.h as f32],
                    units.page.0,
                    units.page.1,
                );
                blit(surf, last, src, slide);
            }
        });
        let head = |r: [f32; 4]| [r[0] + px * 0.6, r[1] + px * 0.2, r[2] - px * 1.2, px * 1.6];
        let (next_label, notes_label) = if ko {
            ("다음 슬라이드", "메모")
        } else {
            ("Next slide", "Notes")
        };
        label(fonts, swash, surf, next_label, head(next), px, MUTED);
        let body = [
            next[0] + px * 0.6,
            next[1] + px * 1.9,
            next[2] - px * 1.2,
            next[3] - px * 2.4,
        ];
        let shown = next_index(view.deck, show).and_then(|i| {
            let id = view.deck.slides().get(i)?.slide_id;
            let dst = fit(body, units.page.0, units.page.1);
            let (w, h) = (dst[2].round() as u32, dst[3].round() as u32);
            with_next(view, fonts, swash, id, w, h, |shot| {
                blit(surf, shot, [0., 0., shot.w as f32, shot.h as f32], dst)
            })
        });
        if shown.is_none() {
            let end = if ko { "발표 끝" } else { "End of show" };
            label(fonts, swash, surf, end, body, px * 1.2, WHITE);
        }
        label(fonts, swash, surf, notes_label, head(notes), px, MUTED);
        let lines = units.notes(&view.active_notes, notes);
        let skip = show.notes_scroll.min(lines.len().saturating_sub(1));
        let (lh, mut top) = (px * 1.35, notes[1] + px * 2.);
        for line in lines.iter().skip(skip) {
            if top + lh > notes[1] + notes[3] {
                break;
            }
            label(
                fonts,
                swash,
                surf,
                line,
                [notes[0] + px * 0.6, top, notes[2] - px * 1.2, lh],
                px,
                WHITE,
            );
            top += lh;
        }
        painted = true;
    }
    painted |= paint_marks(view, show, surf, slide);
    painted |= paint_laser(show, surf, slide);
    if show.presenter_hud {
        surf.fill_rect(bar, [12, 16, 24, 225]);
        let buttons = units.timer_buttons(bar);
        for (r, text) in buttons.iter().zip(timer_labels(show)) {
            surf.fill_rounded_rect(
                [r[0] + 2., r[1] + 2., r[2] - 4., r[3] - 4.],
                px * 0.4,
                [40, 48, 64, 255],
            );
            let width = shape(fonts, text, px, r[3]).1;
            label(
                fonts,
                swash,
                surf,
                text,
                [r[0] + (r[2] - width) / 2., r[1], r[2], r[3]],
                px,
                WHITE,
            );
        }
        let (warning, info) = hud(view, show);
        let left = bar[0] + px;
        let left = left + pill(fonts, swash, surf, warning, left, bar, px) + px;
        label(
            fonts,
            swash,
            surf,
            &info,
            [left, bar[1], buttons[0][0] - left, bar[3]],
            px,
            WHITE,
        );
        painted = true;
    }
    if !show.jump_digits.is_empty() {
        let text = badge(show, ko);
        let right = if show.presenter_hud {
            units.timer_buttons(bar)[0][0]
        } else {
            units.w
        };
        let width = shape(fonts, &text, px, bar[3]).1;
        pill(
            fonts,
            swash,
            surf,
            &text,
            (right - width - px).max(0.),
            bar,
            px,
        );
        painted = true;
    }
    if show.help_open {
        let (title, rows) = help_rows(ko);
        let lh = px * 1.5;
        let (w, h) = (
            (px * 30.).min(units.w),
            (lh * (rows.len() + 2) as f32).min(units.h),
        );
        let card = [(units.w - w) / 2., (units.h - h) / 2., w, h];
        surf.fill_rounded_rect(card, px * 0.6, [20, 26, 38, 240]);
        let mut top = card[1] + px * 0.5;
        label(
            fonts,
            swash,
            surf,
            title,
            [card[0] + px, top, w - px * 2., lh],
            px,
            MUTED,
        );
        for (keys, what) in rows {
            top += lh;
            label(
                fonts,
                swash,
                surf,
                keys,
                [card[0] + px, top, w * 0.4, lh],
                px,
                WHITE,
            );
            label(
                fonts,
                swash,
                surf,
                what,
                [card[0] + w * 0.42, top, w * 0.56, lh],
                px,
                WHITE,
            );
        }
        painted = true;
    }
    painted
}

pub fn emit_slideshow_frame(
    compositor: &mut PixelCompositor<5>,
    out: &mut impl std::io::Write,
    proto: TerminalImageProtocol,
    tracker: &mut PixelLayerTracker,
) -> anyhow::Result<()> {
    compositor.emit(out, proto, tracker, &[])
}

/// Half-block lines of the slide pane, re-rendered only when what they show changes.
#[expect(
    clippy::too_many_arguments,
    reason = "Renders with caller-owned font and media resources"
)]
fn halfblock_slide(
    view: &StudioFrameView<'_>,
    scene: &SlideScene,
    media: &mut MediaCache,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    cols: u16,
    rows: u16,
    slide: [f32; 4],
) -> Vec<Line<'static>> {
    let Some(show) = &view.ui.slideshow else {
        return vec![];
    };
    if cols == 0 || rows == 0 {
        return vec![];
    }
    let elapsed = show.slide_entered_at.elapsed().as_millis() as u64;
    let ink = show.ink_strokes.get(&scene.slide_id).map_or(0, |s| {
        s.iter().map(|s| s.points_norm.len() + 1).sum::<usize>()
    });
    let marks = super::geom::hash_of(&(
        build_hidden(view),
        emphasized(view.active_animations, show.build_step, elapsed),
        ink,
    ));
    let t = progress(view);
    let key = (
        view.session_id,
        view.deck_epoch,
        view.scene_gen,
        scene.slide_id,
        show.build_step,
        marks,
        cols,
        rows,
        t.map(|t| (t * 32.) as u16),
    );
    let cached = FRAMES.with_borrow(|f| {
        f.half
            .as_ref()
            .filter(|(k, _)| *k == key)
            .map(|(_, lines)| lines.clone())
    });
    if let Some(lines) = cached {
        return lines;
    }
    // Two pixels per half block each way, for smoother edges.
    let (w, h) = (u32::from(cols) * 2, u32::from(rows) * 4);
    let dst = slide.map(|v| v * 2.);
    let mut rgba = render_slide(view, scene, media, fonts, swash, w, h, dst);
    if let Some(t) = t {
        transition(view, &mut rgba, w, h, t);
    }
    paint_marks(view, show, &mut PixelSurface::new(&mut rgba, w, h), dst);
    let lines = render_halfblocks_rgba(&rgba, w, h, cols, rows, (0, 0, 0)).unwrap_or_default();
    FRAMES.with_borrow_mut(|f| {
        f.last = Some(Shot { w, h, rgba });
        f.half = Some((key, lines.clone()));
    });
    lines
}

pub fn render_slideshow_halfblock(
    frame: &mut Frame<'_>,
    view: &StudioFrameView<'_>,
    scene: &SlideScene,
    media: &mut MediaCache,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
) {
    let area = frame.area();
    let Some(show) = text_backdrop(frame, view) else {
        return;
    };
    let units = Units::new(view, area.width.into(), area.height.into(), Mode::Half);
    if !show.grid_open {
        let [pane, ..] = units.panes(show.presenter_hud);
        let cells = offset(units.cells(pane), area);
        let slide = units.slide(pane);
        let local = [slide[0] - pane[0], slide[1] - pane[1], slide[2], slide[3]];
        let (cols, rows) = (cells.width, cells.height);
        let lines = halfblock_slide(view, scene, media, fonts, swash, cols, rows, local);
        let buf = frame.buffer_mut();
        for (row, line) in cells.rows().zip(&lines) {
            buf.set_line(row.x, row.y, line, row.width);
        }
        text_laser(buf, show, offset(units.cells(slide), area));
        if show.presenter_hud {
            text_presenter(buf, view, show, &units, area, Some((fonts, swash)));
        }
    }
    text_chrome(frame, view, show, &units, area);
}

pub fn render_slideshow_text(
    frame: &mut Frame<'_>,
    view: &StudioFrameView<'_>,
    scene: &SlideScene,
) {
    let area = frame.area();
    let Some(show) = text_backdrop(frame, view) else {
        return;
    };
    let units = Units::new(view, area.width.into(), area.height.into(), Mode::Text);
    if !show.grid_open {
        let [pane, ..] = units.panes(show.presenter_hud);
        let buf = frame.buffer_mut();
        let cells = offset(units.cells(pane), area);
        super::text_ui::slide_card(buf, view, &mut Default::default(), cells, Some(scene));
        let slide = offset(units.cells(units.slide(pane)), area);
        let style = Style::default().fg(Color::Rgb(228, 32, 32));
        let ink = view
            .deck
            .slides()
            .get(show.slide_index)
            .and_then(|s| show.ink_strokes.get(&s.slide_id));
        for &point in ink.into_iter().flatten().flat_map(|s| &s.points_norm) {
            if let Some(cell) = cell_at(slide, point) {
                buf[cell].set_symbol("•").set_style(style);
            }
        }
        text_laser(buf, show, slide);
        if show.presenter_hud {
            text_presenter(buf, view, show, &units, area, None);
        }
    }
    text_chrome(frame, view, show, &units, area);
}

/// Clear the frame for the show; a blank screen is all that shows.
fn text_backdrop<'a>(
    frame: &mut Frame<'_>,
    view: &'a StudioFrameView<'_>,
) -> Option<&'a SlideshowState> {
    let area = frame.area();
    if area.is_empty() {
        return None;
    }
    if let Some(color) = blank_color(view) {
        let bg = if color == BLACK {
            Color::Black
        } else {
            Color::White
        };
        fill_surface(frame.buffer_mut(), area, Style::default().bg(bg));
        return None;
    }
    let show = view.ui.slideshow.as_ref()?;
    let style = Style::default().bg(Color::Black).fg(Color::White);
    fill_surface(frame.buffer_mut(), area, style);
    Some(show)
}

fn cell_at(slide: Rect, [u, v]: [f32; 2]) -> Option<(u16, u16)> {
    if slide.is_empty() {
        return None;
    }
    let x = slide.x + (u * f32::from(slide.width - 1)).round() as u16;
    let y = slide.y + (v * f32::from(slide.height - 1)).round() as u16;
    Some((x, y))
}

fn text_laser(buf: &mut Cells, show: &SlideshowState, slide: Rect) {
    for &(point, _) in &show.laser_trail {
        if let Some(cell) = cell_at(slide, point) {
            buf[cell].set_symbol("●").set_fg(Color::Red);
        }
    }
}

/// The next slide and the notes beside the slide.
fn text_presenter(
    buf: &mut Cells,
    view: &StudioFrameView<'_>,
    show: &SlideshowState,
    units: &Units,
    area: Rect,
    half: Option<(&mut FontSystem, &mut SwashCache)>,
) {
    let ko = view.ui.ko;
    let [_, next, notes, _] = units.panes(true);
    let frame = Style::default().fg(Color::Rgb(150, 158, 172));
    let text = Style::default().fg(Color::White);
    let block = |title: &'static str| Block::bordered().title(title).border_style(frame);
    let rect = offset(units.cells(next), area);
    let title = if ko { " 다음 " } else { " Next " };
    let inner = block(title).inner(rect);
    block(title).render(rect, buf);
    let upcoming = next_index(view.deck, show).and_then(|i| Some((i, view.deck.slides().get(i)?)));
    match (upcoming, half) {
        (None, _) => {
            let end = if ko { "발표 끝" } else { "End of show" };
            buf.set_stringn(inner.x, inner.y, end, inner.width.into(), text);
        }
        (Some((_, slide)), Some((fonts, swash))) => {
            let r = super::text_ui::stage(inner, units.page.0, units.page.1, units.cell);
            let (w, h) = (u32::from(r.width) * 2, u32::from(r.height) * 4);
            let lines = with_next(view, fonts, swash, slide.slide_id, w, h, |shot| {
                render_halfblocks_rgba(&shot.rgba, shot.w, shot.h, r.width, r.height, (0, 0, 0))
                    .unwrap_or_default()
            });
            for (row, line) in r.rows().zip(lines.iter().flatten()) {
                buf.set_line(row.x, row.y, line, row.width);
            }
        }
        (Some((i, slide)), None) => {
            let mut rows = inner.rows();
            let title = sanitize_terminal_inline(slide_title(view, i));
            if let Some(row) = rows.next() {
                let bold = text.add_modifier(Modifier::BOLD);
                buf.set_stringn(row.x, row.y, &title, row.width.into(), bold);
            }
            let shapes = view.deck.shapes(slide.slide_id).unwrap_or_default();
            let mut lines = vec![];
            super::text_ui::shape_rows(&shapes, inner.width.into(), 0, ko, &mut lines);
            let mut skipped = false;
            let body = lines.into_iter().filter(|(_, line)| {
                if !skipped && sanitize_terminal_inline(line.trim()) == title.trim() {
                    skipped = true;
                    return false;
                }
                true
            });
            for (row, (_, line)) in rows.zip(body) {
                buf.set_stringn(row.x, row.y, line, row.width.into(), text);
            }
        }
    }
    let rect = offset(units.cells(notes), area);
    let title = if ko { " 메모 " } else { " Notes " };
    let inner = block(title).inner(rect);
    block(title).render(rect, buf);
    let lines = units.notes(&view.active_notes, notes);
    let skip = show.notes_scroll.min(lines.len().saturating_sub(1));
    for (row, line) in inner.rows().zip(lines.iter().skip(skip)) {
        buf.set_stringn(row.x, row.y, line, row.width.into(), text);
    }
}

/// The grid, status bar, jump badge and help card of the text views.
fn text_chrome(
    frame: &mut Frame<'_>,
    view: &StudioFrameView<'_>,
    show: &SlideshowState,
    units: &Units,
    area: Rect,
) {
    let style = Style::default().bg(Color::Black).fg(Color::White);
    let pill = view.styles.brand_pill_style(false);
    let buf = frame.buffer_mut();
    if show.grid_open {
        let order = deck_slide_order(view.deck, show);
        for (&i, &card) in order.iter().zip(&units.grid(order.len()).1) {
            let rect = offset(units.cells(card), area);
            let look = if i == show.grid_selected {
                view.styles.nav_selection()
            } else {
                Style::default().bg(Color::Rgb(36, 42, 56)).fg(Color::White)
            };
            fill_surface(buf, rect, look);
            let title = sanitize_terminal_inline(slide_title(view, i));
            let label = truncate_width(&format!(" {}  {title}", i + 1), rect.width.into());
            buf.set_stringn(rect.x, rect.y, label, rect.width.into(), look);
        }
    }
    let row = Rect::new(area.x, area.bottom() - 1, area.width, 1);
    if show.presenter_hud {
        let (warning, info) = hud(view, show);
        fill_surface(buf, row, style);
        Line::from(vec![
            Span::styled(warning, style.bg(Color::Red)),
            Span::styled(info, style),
        ])
        .render(row, buf);
        let bar = units.panes(true)[3];
        for (r, text) in units.timer_buttons(bar).iter().zip(timer_labels(show)) {
            let r = offset(units.cells(*r), area);
            fill_surface(buf, r, pill);
            Line::styled(text, pill).centered().render(r, buf);
        }
    } else {
        let counter = format!(
            " {} / {} ",
            show.slide_index.saturating_add(1),
            view.deck.slides().len()
        );
        Line::styled(counter, style)
            .right_aligned()
            .render(row, buf);
    }
    if !show.jump_digits.is_empty() {
        let mut badge_row = row;
        badge_row.y = badge_row.y.saturating_sub(1).max(area.y);
        Line::styled(badge(show, view.ui.ko), pill)
            .right_aligned()
            .render(badge_row, buf);
    }
    if show.help_open {
        let (title, rows) = help_rows(view.ui.ko);
        let (w, h) = (area.width.min(52), area.height.min(rows.len() as u16 + 2));
        let card = Rect::new(
            area.x + (area.width - w) / 2,
            area.y + (area.height - h) / 2,
            w,
            h,
        );
        let look = Style::default().bg(Color::Rgb(20, 26, 38)).fg(Color::White);
        fill_surface(buf, card, look);
        let block = Block::bordered()
            .title(format!(" {title} "))
            .border_style(look);
        let inner = block.inner(card);
        block.render(card, buf);
        for (row, (keys, what)) in inner.rows().zip(rows) {
            let line = truncate_width(&format!(" {keys:<14} {what}"), row.width.into());
            buf.set_stringn(row.x, row.y, line, row.width.into(), look);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        session::DeckSession,
        studio::{ActionId, SlideViewport, StudioLayout},
    };
    use ratatui::{backend::TestBackend, crossterm::event::KeyModifiers, Terminal};
    use KeyCode::*;

    fn key(app: &mut StudioApp, code: KeyCode) -> SlideshowOutcome {
        handle_slideshow_key(app, KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn mouse(app: &mut StudioApp, kind: MouseEventKind) -> SlideshowOutcome {
        let area = app.layout.canvas;
        handle_slideshow_mouse(
            app,
            MouseEvent {
                kind,
                column: area.x + area.width / 2,
                row: area.y + area.height / 2,
                modifiers: KeyModifiers::NONE,
            },
            area,
        )
    }

    #[test]
    fn visible_navigation_and_explicit_hidden_jump() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        for _ in 0..4 {
            app.perform_action(ActionId::NewSlide);
        }
        for i in [0, 2, 4] {
            app.select_slide_by_index(i);
            app.perform_action(ActionId::ToggleSlideHidden);
        }
        app.start_slideshow(false);
        app.layout = StudioLayout::compute(Rect::new(0, 0, 80, 24), &app.ui);
        assert_eq!(app.current_slide_index(), 1);
        assert!(!advance_slide(&mut app, -1));
        for code in [Right, Down, PageDown, Char(' '), Enter] {
            assert_eq!(key(&mut app, code), RedrawBase);
            assert_eq!(app.current_slide_index(), 3);
            assert_eq!(app.current_slide_id(), Some(app.ui.selected_slide_id));
            assert!(!advance_slide(&mut app, 1));
            assert_eq!(key(&mut app, Left), RedrawBase);
            assert_eq!(app.current_slide_index(), 1);
        }
        for c in "0003".chars() {
            assert_eq!(key(&mut app, Char(c)), RedrawOverlay);
        }
        assert_eq!(key(&mut app, Char('9')), Handled);
        assert_eq!(key(&mut app, Enter), RedrawBase);
        assert_eq!(app.current_slide_index(), 2);
        assert_eq!(
            app.ui.selected_slide_id,
            app.session.deck().slides()[2].slide_id
        );
        assert!(!jump_to_slide_number(&mut app, 0));
        assert!(!jump_to_slide_number(&mut app, 6));
        assert_eq!(key(&mut app, End), RedrawBase);
        assert_eq!(app.current_slide_index(), 3);
        assert_eq!(key(&mut app, Home), RedrawBase);
        assert_eq!(app.current_slide_index(), 1);
        for button in [MouseButton::Left, MouseButton::Right] {
            assert_eq!(mouse(&mut app, MouseEventKind::Down(button)), RedrawBase);
        }
        assert_eq!(key(&mut app, Esc), Exited);
        assert_eq!(app.current_slide_index(), 1);
        assert_eq!(key(&mut app, Right), Ignored);
        Ok(())
    }

    #[test]
    fn laser_and_hud_overlay_clear_without_repainting_the_base() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        app.start_slideshow(false);
        assert!(!app.ui.slideshow.as_ref().unwrap().presenter_hud);
        let area = Rect::new(2, 3, 60, 18);
        app.layout = StudioLayout::compute(area, &app.ui);
        let scene = app.ensure_scene(app.ui.selected_slide_id)?.clone();
        app.viewport = SlideViewport::compute(
            area,
            app.ui.last_cell_px,
            scene.width_pt,
            scene.height_pt,
            1.,
            true,
        );
        let mut comp = PixelCompositor::default();
        assert!(comp.layout(slideshow_regions(area, app.palette()), app.ui.last_cell_px));
        let mut fonts = std::mem::take(&mut app.fonts);
        let mut media = MediaCache::new();
        let mut base = |app: &StudioApp,
                        comp: &mut PixelCompositor<5>,
                        fonts: &mut crate::studio::StudioFonts| {
            paint_slideshow_base(
                &app.frame_view(),
                &scene,
                &mut media,
                &mut fonts.fonts,
                &mut fonts.swash,
                &mut comp.region_mut(SLOT_CANVAS).surface(),
            );
        };
        base(&app, &mut comp, &mut fonts);
        let original = comp.region(SLOT_CANVAS).base_rgba.clone();
        let pixels = original.as_chunks::<4>().0;
        assert!(pixels.contains(&BLACK) && pixels.contains(&[255; 4]));
        let overlay = |app: &StudioApp,
                       comp: &mut PixelCompositor<5>,
                       fonts: &mut crate::studio::StudioFonts| {
            comp.reset_overlays();
            paint_slideshow_overlay(
                &app.frame_view(),
                &mut fonts.fonts,
                &mut fonts.swash,
                &mut comp.region_mut(SLOT_CANVAS).overlay_rgba().unwrap(),
            )
        };
        assert_eq!(key(&mut app, Char('L')), RedrawOverlay);
        for release in [true, false] {
            app.ui.slideshow.as_mut().unwrap().overlay_dirty = false;
            for _ in 0..25 {
                assert_eq!(mouse(&mut app, MouseEventKind::Moved), RedrawOverlay);
            }
            let show = app.ui.slideshow.as_ref().unwrap();
            assert!(show.overlay_dirty && show.laser_trail.len() == 24);
            let (point, alpha) = show.laser_trail[0];
            assert!(alpha < 1. && point.iter().all(|p| (0.5..0.55).contains(p)));
            assert!(overlay(&app, &mut comp, &mut fonts));
            let region = comp.region(SLOT_CANVAS);
            assert_eq!(region.base_rgba, original);
            assert!(region
                .present_rgba()
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[0] > 200 && p[1] < 80));
            let outcome = if release {
                mouse(&mut app, MouseEventKind::Up(MouseButton::Left))
            } else {
                key(&mut app, Char('l'))
            };
            assert_eq!(outcome, RedrawOverlay);
            assert!(app.ui.slideshow.as_ref().unwrap().laser_trail.is_empty());
            assert!(!overlay(&app, &mut comp, &mut fonts));
            assert_eq!(comp.region(SLOT_CANVAS).present_rgba(), original);
        }
        key(&mut app, Char('l'));
        assert_eq!(key(&mut app, Char('P')), RedrawOverlay);
        assert!(overlay(&app, &mut comp, &mut fonts));
        assert_ne!(comp.region(SLOT_CANVAS).present_rgba(), original);
        for (c, color) in [('B', BLACK), ('W', [255; 4])] {
            mouse(&mut app, MouseEventKind::Drag(MouseButton::Left));
            assert_eq!(key(&mut app, Char(c)), RedrawBase);
            assert_eq!(mouse(&mut app, MouseEventKind::Moved), Ignored);
            base(&app, &mut comp, &mut fonts);
            assert!(!overlay(&app, &mut comp, &mut fonts));
            assert!(comp
                .region(SLOT_CANVAS)
                .present_rgba()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == color));
            key(&mut app, Char(c));
        }
        Ok(())
    }

    #[test]
    fn kitty_reuses_and_restores_all_five_slots() -> anyhow::Result<()> {
        let app = StudioApp::blank(false, false)?;
        let area = Rect::new(0, 0, 120, 36);
        let layout = StudioLayout::compute(area, &app.ui);
        let rects = [
            layout.top,
            layout.left,
            layout.canvas,
            layout.notes,
            layout.status,
        ];
        let studio = std::array::from_fn(|i| RegionSpec {
            rect: rects[i],
            background: app.palette().chrome_bg,
            kitty_base: SLOT_KITTY_BASES[i],
        });
        let show = slideshow_regions(area, app.palette());
        let mut comp = PixelCompositor::default();
        let mut tracker = PixelLayerTracker::new();
        for regions in [studio, show, studio] {
            assert!(comp.layout(regions, (4, 8)));
            let mut bytes = Vec::new();
            emit_slideshow_frame(
                &mut comp,
                &mut bytes,
                TerminalImageProtocol::Kitty,
                &mut tracker,
            )?;
            let output = String::from_utf8(bytes)?;
            assert!(output.contains("\x1b_G") && output.contains("i=4300"));
            for (slot, spec) in regions.iter().enumerate() {
                assert_eq!(spec.kitty_base, SLOT_KITTY_BASES[slot]);
                let expected = if regions == studio {
                    rects[slot]
                } else if slot == SLOT_CANVAS {
                    area
                } else {
                    Rect::ZERO
                };
                assert_eq!(comp.region(slot).rect, expected);
                assert_eq!(comp.placed_bands(slot) > 0, !expected.is_empty());
            }
        }
        Ok(())
    }

    #[test]
    fn halfblock_hud_is_opt_in_localized_and_hidden_while_blank() -> anyhow::Result<()> {
        let mut app = StudioApp::new(
            DeckSession::open("tests/fixtures/deck_kr.pptx")?,
            false,
            true,
        );
        // The fixture uses text boxes. Give slide two an actual title placeholder.
        app.select_slide_by_index(1);
        app.perform_action(ActionId::EditTitle);
        app.draft = "다음 분기 계획".into();
        app.commit_inline_edit();
        app.start_slideshow(false);
        let scene = app.ensure_scene(app.ui.selected_slide_id)?.clone();
        let mut fonts = std::mem::take(&mut app.fonts);
        let mut media = MediaCache::new();
        let mut draw = |app: &StudioApp| -> anyhow::Result<_> {
            let mut term = Terminal::new(TestBackend::new(120, 30))?;
            term.draw(|frame| {
                render_slideshow_halfblock(
                    frame,
                    &app.frame_view(),
                    &scene,
                    &mut media,
                    &mut fonts.fonts,
                    &mut fonts.swash,
                )
            })?;
            Ok(term.backend().buffer().clone())
        };
        let buf = draw(&app)?;
        let text: String = buf.content.iter().map(|c| c.symbol()).collect();
        assert!(text.contains("1 / 2"), "{text}");
        // Real half blocks above the counter row, in more than one color.
        let slide = &buf.content[..120 * 29];
        assert!(slide
            .iter()
            .all(|c| matches!(c.symbol(), "▀" | "▄" | "█" | " ")));
        let colors: std::collections::BTreeSet<_> = slide
            .iter()
            .filter(|c| c.symbol() != " ")
            .map(|c| format!("{:?}{:?}", c.fg, c.bg))
            .collect();
        assert!(colors.len() > 2, "{colors:?}");
        assert!(!text.contains("동일 화면"));
        key(&mut app, Char('p'));
        for (ko, warning) in [(false, "Same screen"), (true, "동일 화면")] {
            app.ui.ko = ko;
            let buf = draw(&app)?;
            let line: String = buf
                .content
                .iter()
                .rev()
                .take(120)
                .rev()
                .map(|c| c.symbol())
                .collect();
            let compact = line.replace(' ', "");
            assert!(compact.contains(&warning.replace(' ', "")));
            assert!(
                compact.contains(if ko { "슬라이드1/2" } else { "Slide1/2" })
                    && compact.contains("다음분기계획")
                    && compact.contains("메모")
            );
        }
        for (c, color) in [('b', Color::Black), ('w', Color::White)] {
            key(&mut app, Char(c));
            assert!(draw(&app)?
                .content
                .iter()
                .all(|c| c.bg == color && c.symbol() == " "));
        }
        Ok(())
    }

    #[test]
    fn jumps_respect_transformed_links_and_bad_indices() -> anyhow::Result<()> {
        for text in [false, true] {
            let mut app = StudioApp::blank(false, text)?;
            app.protocol = if text {
                TerminalImageProtocol::Halfblock
            } else {
                TerminalImageProtocol::Kitty
            };
            app.perform_action(ActionId::NewSlide);
            app.perform_action(ActionId::NewSlide);
            let target_slide_id = app.session.deck().slides()[2].slide_id;
            app.start_slideshow(false);
            app.prepare_layout(Rect::new(3, 4, 120, 40), (8, 16));
            app.ensure_scene(app.current_slide_id().unwrap())?;
            let scene = &mut app.scene.as_mut().unwrap().2;
            scene.links.push(crate::render::LinkRegion {
                rect_pt: [0., 0., 100., 100.],
                transform: [
                    1.,
                    0.,
                    0.,
                    1.,
                    scene.width_pt / 2. - 50.,
                    scene.height_pt / 2. - 50.,
                ],
                target: bitefoundry_pptx::HyperlinkAction::SlideJump {
                    rel_id: "link".into(),
                    target_slide_id,
                },
            });
            assert_eq!(
                mouse(&mut app, MouseEventKind::Down(MouseButton::Left)),
                RedrawBase
            );
            assert_eq!(app.current_slide_id(), Some(target_slide_id));
            app.ui.slideshow.as_mut().unwrap().slide_index = usize::MAX;
            assert!(!advance_slide(&mut app, 1));
            assert!(!advance_slide(&mut app, -1));
            assert_eq!(key(&mut app, Char(if text { 'Q' } else { 'q' })), Exited);
        }
        let mut pixels = [0; 16];
        let surface = PixelSurface::new(&mut pixels, 2, 2);
        for (w, h) in [(0., 10.), (10., 0.)] {
            assert_eq!(fitted(&surface, w, h), [0.; 4])
        }
        Ok(())
    }

    #[test]
    fn live_jump_badge_and_hud_shortcuts() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(false, true)?;
        app.start_slideshow(false);
        for (c, enabled) in [('h', true), ('H', false), ('p', true), ('P', false)] {
            assert_eq!(key(&mut app, Char(c)), RedrawOverlay);
            assert_eq!(app.ui.slideshow.as_ref().unwrap().presenter_hud, enabled);
        }
        for d in ['1', '2'] {
            assert_eq!(key(&mut app, Char(d)), RedrawOverlay)
        }
        let mut term = Terminal::new(TestBackend::new(80, 24))?;
        term.draw(|f| app.draw_text(f).unwrap())?;
        let text: String = term
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("Go to slide: 12_"));
        assert_eq!(key(&mut app, Backspace), RedrawOverlay);
        assert_eq!(key(&mut app, Enter), RedrawBase);
        assert!(app.ui.slideshow.as_ref().unwrap().jump_digits.is_empty());
        Ok(())
    }
}
