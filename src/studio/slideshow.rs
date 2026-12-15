//! Full-screen playback. Pointer movement only changes the canvas overlay.
use super::{SlideshowState, StudioApp, StudioFrameView, SLOT_CANVAS, SLOT_KITTY_BASES};
use crate::render::{render_scene_to_surface, MediaCache, SlideScene};
use bitefoundry_media::{PixelLayerTracker, TerminalImageProtocol};
use bitefoundry_pixel_ui::{
    ui_font_px, PixelCompositor, PixelSurface, RegionSpec, StudioPalette, UiFontRole,
};
use bitefoundry_runtime::sanitize_terminal_inline;
use bitefoundry_tui_chrome::{fill_surface, is_actionable_key, truncate_width};
use cosmic_text::{Attrs, Buffer, Color as Ink, FontSystem, Metrics, Shaping, SwashCache, Wrap};
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind},
    layout::{Margin, Rect},
    style::{Color, Style},
    text::{Line, Span},
    Frame,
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

/// Advance transitions, builds and timings due by `now`. Stage 3B-1.
pub fn tick(app: &mut StudioApp, now: std::time::Instant) -> SlideshowOutcome {
    let _ = (app, now);
    Ignored
}

pub fn advance_slide(app: &mut StudioApp, delta: isize) -> bool {
    let Some(show) = &app.ui.slideshow else {
        return false;
    };
    let slides = app.session.deck().slides();
    let index = show.slide_index;
    if index >= slides.len() {
        return false;
    }
    let Some(skip) = delta.unsigned_abs().checked_sub(1) else {
        return false;
    };
    let next = if delta > 0 {
        slides
            .get(index + 1..)
            .unwrap_or_default()
            .iter()
            .filter(|s| !s.hidden)
            .nth(skip)
    } else {
        slides
            .get(..index)
            .unwrap_or_default()
            .iter()
            .rev()
            .filter(|s| !s.hidden)
            .nth(skip)
    };
    let Some(target) = next else { return false };
    jump_to_slide_number(app, target.index + 1)
}

pub fn jump_to_slide_number(app: &mut StudioApp, one_based: usize) -> bool {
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

pub fn handle_slideshow_key(app: &mut StudioApp, key: KeyEvent) -> SlideshowOutcome {
    use KeyCode::*;
    let Some(show) = &mut app.ui.slideshow else {
        return Ignored;
    };
    if !is_actionable_key(key) {
        return Ignored;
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
            if jump_to_slide_number(app, n) {
                RedrawBase
            } else {
                RedrawOverlay
            }
        }
        Char(' ') | Right | Down | PageDown | Enter => moved(advance_slide(app, 1)),
        Left | Up | PageUp | Backspace => moved(advance_slide(app, -1)),
        Home | End => {
            let mut slides = app.session.deck().slides().iter().filter(|s| !s.hidden);
            let target = if key.code == Home {
                slides.next()
            } else {
                slides.next_back()
            };
            let Some(slide) = target else { return Handled };
            moved(jump_to_slide_number(app, slide.index + 1))
        }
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
        Esc | Char('q' | 'Q') => {
            app.exit_slideshow();
            Exited
        }
        _ => Ignored,
    }
}

fn jump_link(app: &mut StudioApp, mouse: MouseEvent, area: Rect) -> Option<usize> {
    let id = app.current_slide_id()?;
    let viewport = app.viewport;
    let cell = app.ui.last_cell_px;
    let text = app.text_ui || app.protocol == TerminalImageProtocol::Halfblock;
    let scene = app.ensure_scene(id).ok()?;
    let [x, y] = if text {
        let slide = super::text_ui::stage(area, scene.width_pt, scene.height_pt, cell)
            .inner(Margin::new(1, 1));
        if !slide.contains((mouse.column, mouse.row).into()) {
            return None;
        }
        [
            (f32::from(mouse.column - slide.x) + 0.5) * scene.width_pt / f32::from(slide.width),
            (f32::from(mouse.row - slide.y) + 0.5) * scene.height_pt / f32::from(slide.height),
        ]
    } else {
        let px = [
            (mouse.column as f32 + 0.5) * cell.0 as f32,
            (mouse.row as f32 + 0.5) * cell.1 as f32,
        ];
        viewport.px_to_norm(px)?;
        viewport.px_to_pt(px)
    };
    let target = scene.links.iter().rev().find_map(|link| {
        let bitefoundry_pptx::HyperlinkAction::SlideJump {
            target_slide_id, ..
        } = link.target
        else {
            return None;
        };
        let [a, b, c, d, tx, ty] = link.transform;
        let mut point = tiny_skia::Point::from_xy(x, y);
        tiny_skia::Transform::from_row(a, b, c, d, tx, ty)
            .invert()?
            .map_point(&mut point);
        let [left, top, w, h] = link.rect_pt;
        ((left..=left + w).contains(&point.x) && (top..=top + h).contains(&point.y))
            .then_some(target_slide_id)
    })?;
    app.session
        .deck()
        .slides()
        .iter()
        .position(|s| s.slide_id == target)
        .map(|i| i + 1)
}

pub fn handle_slideshow_mouse(
    app: &mut StudioApp,
    mouse: MouseEvent,
    area: Rect,
) -> SlideshowOutcome {
    use MouseEventKind::*;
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
    match mouse.kind {
        Down(MouseButton::Left) if !show.laser_on => {
            if !show.blackout && !show.whiteout {
                if let Some(n) = jump_link(app, mouse, area) {
                    return moved(jump_to_slide_number(app, n));
                }
            }
            moved(advance_slide(app, 1))
        }
        Down(MouseButton::Right) => moved(advance_slide(app, -1)),
        Moved | Drag(_) | Down(MouseButton::Left)
            if show.laser_on && !show.blackout && !show.whiteout =>
        {
            let [x, y, w, h] = app.viewport.canvas_px;
            let pixel = [
                x + (f32::from(mouse.column - area.x) + 0.5) * w / f32::from(area.width),
                y + (f32::from(mouse.row - area.y) + 0.5) * h / f32::from(area.height),
            ];
            let Some(point) = app.viewport.px_to_norm(pixel) else {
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
        _ => Ignored,
    }
}

const BLACK: [u8; 4] = [0, 0, 0, 255];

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
        Some([255; 4])
    } else {
        None
    }
}

// Surface coordinates are local. The half-block surface has one pixel per column.
fn fitted(surf: &PixelSurface<'_>, w: f32, h: f32) -> [f32; 4] {
    let (width, height) = (surf.width() as f32, surf.height() as f32);
    if !(w > 0. && h > 0.) {
        return [0.; 4];
    }
    let scale = (width / w).min(height / h);
    let (w, h) = (w * scale, h * scale);
    [(width - w) / 2., (height - h) / 2., w, h]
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
    surf.clear(BLACK);
    let dst = fitted(surf, scene.width_pt, scene.height_pt);
    let key = super::chrome::studio_media_key(view.session_id, view.media_epoch);
    render_scene_to_surface(scene, view.deck, key, media, fonts, swash, surf, dst);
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

fn hud(view: &StudioFrameView<'_>, show: &SlideshowState) -> (&'static str, String) {
    let slides = view.deck.slides();
    let next = slides
        .iter()
        .skip(show.slide_index.saturating_add(1))
        .find(|s| !s.hidden)
        .map(|s| {
            s.title.as_deref().unwrap_or(if view.ui.ko {
                "(제목 없음)"
            } else {
                "(Untitled)"
            })
        })
        .unwrap_or("—");
    let elapsed = show.started_at.elapsed().as_secs();
    let (warning, label, slide) = if view.ui.ko {
        ("동일 화면", "다음", "슬라이드")
    } else {
        ("Same screen", "Next", "Slide")
    };
    let title = truncate_width(&sanitize_terminal_inline(next), 24);
    let notes = truncate_width(&sanitize_terminal_inline(&view.active_notes), 64);
    (
        warning,
        format!(
            " {slide} {}/{}  {:02}:{:02}  {label} · {title}   {notes}",
            show.slide_index.saturating_add(1),
            slides.len(),
            elapsed / 60,
            elapsed % 60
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
    let size = &view.deck.summary().slide_size;
    let rect = fitted(surf, size.cx_emu as f32, size.cy_emu as f32);
    let laser = paint_laser(show, surf, rect);
    if !show.presenter_hud && show.jump_digits.is_empty() {
        return laser;
    }
    let (warning, info) = hud(view, show);
    let px = ui_font_px(view.cell_px, UiFontRole::Secondary, surf.height() as i32).max(1) as f32;
    let height = (px * 2.).min(surf.height() as f32);
    let top = surf.height() as f32 - height;
    if show.presenter_hud {
        surf.fill_rect([0., top, surf.width() as f32, height], [12, 16, 24, 225]);
    }
    let mut line = Buffer::new_empty(Metrics::new(px, height));
    line.set_wrap(Wrap::None);
    let mut left = px;
    let jump = badge(show, view.ui.ko);
    for (text, pill, right) in [
        (warning, true, false),
        (info.as_str(), false, false),
        (jump.as_str(), true, true),
    ] {
        if (right && show.jump_digits.is_empty()) || (!right && !show.presenter_hud) {
            continue;
        }
        line.set_text(text, &Attrs::new(), Shaping::Advanced, None);
        let mut x0 = left as i32;
        if pill {
            line.shape_until_scroll(fonts, false);
            let width = line.layout_runs().next().map_or(0., |r| r.line_w);
            if right {
                left = (surf.width() as f32 - width - px).max(0.);
                x0 = left as i32;
            }
            surf.fill_rounded_rect(
                [
                    left - px * 0.5,
                    top + height * 0.12,
                    width + px,
                    height * 0.76,
                ],
                px * 0.45,
                [174, 61, 30, 255],
            );
            left += width + px;
        }
        line.draw(
            fonts,
            swash,
            Ink::rgb(255, 255, 255),
            |x, y, _, _, color| {
                surf.blend_mask(
                    (x + x0) as u32,
                    (y + top as i32) as u32,
                    [255; 4],
                    color.a(),
                );
            },
        );
    }
    true
}

pub fn emit_slideshow_frame(
    compositor: &mut PixelCompositor<5>,
    out: &mut impl std::io::Write,
    proto: TerminalImageProtocol,
    tracker: &mut PixelLayerTracker,
) -> anyhow::Result<()> {
    compositor.emit(out, proto, tracker, &[])
}

pub fn render_slideshow_halfblock(
    frame: &mut Frame<'_>,
    view: &StudioFrameView<'_>,
    scene: &SlideScene,
    _media: &mut MediaCache,
    _fonts: &mut FontSystem,
    _swash: &mut SwashCache,
) {
    render_slideshow_text(frame, view, scene);
}

pub fn render_slideshow_text(
    frame: &mut Frame<'_>,
    view: &StudioFrameView<'_>,
    scene: &SlideScene,
) {
    let area = frame.area();
    if area.is_empty() {
        return;
    }
    if let Some(color) = blank_color(view) {
        let bg = if color == BLACK {
            Color::Black
        } else {
            Color::White
        };
        fill_surface(frame.buffer_mut(), area, Style::default().bg(bg));
        return;
    }
    let Some(show) = &view.ui.slideshow else {
        return;
    };
    let style = Style::default().bg(Color::Black).fg(Color::White);
    fill_surface(frame.buffer_mut(), area, style);
    super::text_ui::slide_card(
        frame.buffer_mut(),
        view,
        &mut Default::default(),
        area,
        Some(scene),
    );
    let card = super::text_ui::stage(area, scene.width_pt, scene.height_pt, view.cell_px)
        .inner(Margin::new(1, 1));
    if !card.is_empty() {
        for &([u, v], _) in &show.laser_trail {
            let x = card.x + (u * (card.width - 1) as f32).round() as u16;
            let y = card.y + (v * (card.height - 1) as f32).round() as u16;
            frame.buffer_mut()[(x, y)]
                .set_symbol("●")
                .set_fg(Color::Red);
        }
    }
    let row = Rect::new(area.x, area.bottom() - 1, area.width, 1);
    if show.presenter_hud {
        let (warning, info) = hud(view, show);
        fill_surface(frame.buffer_mut(), row, style);
        frame.render_widget(
            Line::from(vec![
                Span::styled(warning, style.bg(Color::Red)),
                Span::styled(info, style),
            ]),
            row,
        );
    } else {
        let counter = format!(
            " {} / {} ",
            show.slide_index.saturating_add(1),
            view.deck.slides().len()
        );
        frame.render_widget(Line::styled(counter, style).right_aligned(), row);
    }
    if !show.jump_digits.is_empty() {
        let mut badge_row = row;
        badge_row.y = badge_row.y.saturating_sub(1).max(area.y);
        frame.render_widget(
            Line::styled(badge(show, view.ui.ko), view.styles.brand_pill_style(false))
                .right_aligned(),
            badge_row,
        );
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
        assert!(
            text.contains("1 / 2") && text.replace(' ', "").contains("매출"),
            "{text}"
        );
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
