//! Full-screen playback. Pointer movement only changes the canvas overlay.
use super::{SlideshowState, StudioApp, StudioFrameView, SLOT_CANVAS, SLOT_KITTY_BASES};
use crate::render::{render_scene_to_surface, MediaCache, SlideScene};
use bitefoundry_media::{render_halfblocks_rgba, PixelLayerTracker, TerminalImageProtocol};
use bitefoundry_pixel_ui::{
    ui_font_px, PixelCompositor, PixelSurface, RegionSpec, StudioPalette, UiFontRole,
};
use bitefoundry_runtime::sanitize_terminal_inline;
use bitefoundry_tui_chrome::{fill_surface, is_actionable_key, truncate_width};
use cosmic_text::{Attrs, Buffer, Color as Ink, FontSystem, Metrics, Shaping, SwashCache, Wrap};
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind},
    layout::Rect,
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

pub fn advance_slide(app: &mut StudioApp, delta: isize) -> bool {
    let Some(show) = &app.ui.slideshow else {
        return false;
    };
    let slides = app.session.deck().slides();
    let index = show.slide_index;
    let Some(skip) = delta.unsigned_abs().checked_sub(1) else {
        return false;
    };
    let next = if delta > 0 {
        slides[index + 1..].iter().filter(|s| !s.hidden).nth(skip)
    } else {
        slides[..index].iter().rev().filter(|s| !s.hidden).nth(skip)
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
            }
            Handled
        }
        Enter if !show.jump_digits.is_empty() => {
            let n = show.jump_digits.parse().unwrap_or_default();
            show.jump_digits.clear();
            moved(jump_to_slide_number(app, n))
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
        Char('p' | 'P') => {
            show.presenter_hud = !show.presenter_hud;
            overlay_changed(show)
        }
        Esc | Char('q') => {
            app.exit_slideshow();
            Exited
        }
        _ => Ignored,
    }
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
        Down(MouseButton::Left) if !show.laser_on => moved(advance_slide(app, 1)),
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
    render_scene_to_surface(
        scene,
        view.deck,
        view.deck_epoch,
        media,
        fonts,
        swash,
        surf,
        dst,
    );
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
        .skip(show.slide_index + 1)
        .find(|s| !s.hidden)
        .map(|s| s.title.as_deref().unwrap_or("(Untitled)"))
        .unwrap_or("—");
    let elapsed = show.started_at.elapsed().as_secs();
    let (warning, label) = if view.ui.ko {
        ("동일 화면", "다음")
    } else {
        ("Same screen", "Next")
    };
    let title = truncate_width(&sanitize_terminal_inline(next), 24);
    let notes = truncate_width(&sanitize_terminal_inline(&view.active_notes), 64);
    (
        warning,
        format!(
            " Slide {}/{}  {:02}:{:02}  {label} · {title}   {notes}",
            show.slide_index + 1,
            slides.len(),
            elapsed / 60,
            elapsed % 60
        ),
    )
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
    if !show.presenter_hud {
        return laser;
    }
    let (warning, info) = hud(view, show);
    let px = ui_font_px(view.cell_px, UiFontRole::Secondary, surf.height() as i32).max(1) as f32;
    let height = (px * 2.).min(surf.height() as f32);
    let top = surf.height() as f32 - height;
    surf.fill_rect([0., top, surf.width() as f32, height], [12, 16, 24, 225]);
    let mut line = Buffer::new_empty(Metrics::new(px, height));
    line.set_wrap(Wrap::None);
    let mut left = px;
    for (text, pill) in [(warning, true), (info.as_str(), false)] {
        line.set_text(text, &Attrs::new(), Shaping::Advanced, None);
        let x0 = left as i32;
        if pill {
            line.shape_until_scroll(fonts, false);
            let width = line.layout_runs().next().map_or(0., |r| r.line_w);
            surf.fill_rounded_rect(
                [left * 0.5, top + height * 0.12, width + px, height * 0.76],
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
    media: &mut MediaCache,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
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
    let (w, h) = (u32::from(area.width), u32::from(area.height) * 2);
    let mut rgba = vec![0; w as usize * h as usize * 4];
    let mut surf = PixelSurface::new(&mut rgba, w, h);
    paint_slideshow_base(view, scene, media, fonts, swash, &mut surf);
    if let Some(show) = &view.ui.slideshow {
        let rect = fitted(&surf, scene.width_pt, scene.height_pt);
        paint_laser(show, &mut surf, rect);
    }
    let lines = render_halfblocks_rgba(&rgba, w, h, area.width, area.height, (0, 0, 0))
        .expect("tightly packed half-block raster");
    for (row, line) in area.rows().zip(lines) {
        frame.buffer_mut().set_line(row.x, row.y, &line, row.width);
    }
    if let Some(show) = view.ui.slideshow.as_ref().filter(|s| s.presenter_hud) {
        let (warning, info) = hud(view, show);
        let row = Rect::new(area.x, area.bottom() - 1, area.width, 1);
        let style = Style::default().bg(Color::Black).fg(Color::White);
        fill_surface(frame.buffer_mut(), row, style);
        frame.render_widget(
            Line::from(vec![
                Span::styled(warning, style.bg(Color::Red)),
                Span::styled(info, style),
            ]),
            row,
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
        for c in "00039".chars() {
            assert_eq!(key(&mut app, Char(c)), Handled);
        }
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
        assert!(buf.content.iter().all(|c| c.symbol() == "▀"));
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
                compact.contains("Slide1/2")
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
}
