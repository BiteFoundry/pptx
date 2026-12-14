//! Each surface starts at its slot's origin. Mouse and cursor coordinates stay absolute.
use super::{actions, ActionId, EditMode, RibbonTabId, StudioFrameView, StudioHit};
use crate::render::{render_scene_to_surface, MediaCache, SlideScene};
use bitefoundry_pixel_ui::{
    cell_pixels, ui_font_px, DrawCtx, PixelHitCollector, PixelSurface, PxRect, Rgba, UiFontRole,
};
use bitefoundry_tui_chrome::{centered_modal_rect, selection_offset, Editor};
use bitefoundry_tui_mouse::HitMap;
use cosmic_text::{Attrs, FontSystem, SwashCache};
use ratatui::layout::{Margin, Rect};
use tiny_skia::PathBuilder;
use UiFontRole::{Primary, ScaleBadge, Secondary};

pub(super) fn columns(row: &mut Rect, width: u16) -> Rect {
    let span = Rect {
        width: width.min(row.width),
        ..*row
    };
    row.x = span.right();
    row.width -= span.width;
    span
}

pub(super) fn rows(area: &mut Rect, height: u16) -> Rect {
    let band = Rect {
        height: height.min(area.height),
        ..*area
    };
    area.y = band.bottom();
    area.height -= band.height;
    band
}

pub(super) struct Chrome<'a, 'b> {
    pub ctx: &'a mut DrawCtx<'b>,
    pub hits: &'a mut HitMap<StudioHit>,
    pub area: Rect,
    pub cell: (u16, u16),
    pub hover: Option<StudioHit>,
}

impl<'a, 'b> Chrome<'a, 'b> {
    pub fn new(
        view: &StudioFrameView<'_>,
        area: Rect,
        ctx: &'a mut DrawCtx<'b>,
        hits: &'a mut HitMap<StudioHit>,
    ) -> Self {
        Self {
            ctx,
            area,
            hits,
            cell: view.cell_px,
            hover: view.ui.hover,
        }
    }

    pub fn px(&self, r: Rect) -> PxRect {
        cell_pixels(r, self.area, self.cell)
    }

    pub fn register(&mut self, area: Rect, hit: StudioHit) {
        PixelHitCollector {
            area,
            hits: self.hits,
        }
        .register(area.x, area.right(), hit);
    }

    fn size(&self, role: UiFontRole) -> f32 {
        ui_font_px(self.cell, role, self.cell.1.into()) as f32
    }

    fn width(&mut self, text: &str, role: UiFontRole) -> u16 {
        let w = self.ctx.measure_text(text, self.size(role), Attrs::new());
        (w / f32::from(self.cell.0)).ceil() as u16
    }

    pub fn center(&mut self, r: Rect, text: &str, color: Rgba, role: UiFontRole) {
        let [x, y, w, h] = self.px(r);
        let px = self.size(role);
        let advance = self.ctx.measure_text(text, px, Attrs::new());
        let pad = ((w - advance) * 0.5).floor().max(0.);
        self.ctx
            .draw_text(text, [x + pad, y, w - pad, h], px, color, Attrs::new());
    }

    pub fn label(&mut self, r: Rect, text: &str, color: Rgba, role: UiFontRole) {
        self.ctx
            .draw_text(text, self.px(r), self.size(role), color, Attrs::new());
    }

    fn pill(&mut self, r: Rect, color: Rgba) {
        let [x, y, w, h] = self.px(r);
        let pad = ((h - f32::from(self.cell.1) * 1.4) * 0.5).round().max(1.);
        self.ctx
            .surf
            .fill_rounded_rect([x + 2., y + pad, w - 4., h - pad * 2.], h * 0.2, color);
    }

    pub fn button(&mut self, r: Rect, hit: StudioHit, label: &str, active: bool) {
        if r.is_empty() {
            return;
        }
        self.register(r, hit);
        let p = self.ctx.palette;
        let bg = match (active, self.hover == Some(hit)) {
            (true, true) => p.accent_soft_hover,
            (true, false) => p.accent_soft,
            (false, true) => p.btn_hover,
            (false, false) => p.surface_elevated,
        };
        self.pill(r, bg);
        self.center(r, label, if active { p.accent } else { p.ink }, Secondary);
    }

    fn ribbon(&mut self, mut area: Rect, view: &StudioFrameView<'_>) {
        let p = self.ctx.palette;
        let ko = view.ui.ko;
        let mut tabs = rows(&mut area, 1);
        self.ctx.surf.fill_rect(self.px(tabs), p.chrome_bar);
        for (i, tab) in RibbonTabId::ALL.into_iter().enumerate() {
            let label = tab.label(ko);
            let remaining = (RibbonTabId::ALL.len() - i) as u16;
            let width = (self.width(label, Secondary) + 4).min(tabs.width / remaining);
            let r = columns(&mut tabs, width);
            let hit = StudioHit::RibbonTab(tab);
            self.register(r, hit);
            let active = view.ui.active_tab == tab;
            let [x, y, w, h] = self.px(r);
            if self.hover == Some(hit) {
                self.pill(r, p.btn_hover);
            }
            if active {
                self.ctx
                    .surf
                    .fill_rect([x + 2., y + h - 2., w - 4., 2.], p.accent);
            }
            self.center(
                r,
                label,
                if active { p.accent } else { p.ink_soft },
                Secondary,
            );
        }

        let mut count = actions::tab_actions(view.ui.active_tab).count() as u16;
        for meta in actions::tab_actions(view.ui.active_tab) {
            let label = meta.label(ko);
            let key = meta.shortcut;
            let label_w = self.width(label, Secondary);
            let key_w = self.width(key, ScaleBadge) + 1;
            let budget = area.width / count;
            count -= 1;
            let mut r = columns(&mut area, budget.min(23));
            let hit = StudioHit::Action(meta.id);
            self.register(r, hit);
            let hovered = self.hover == Some(hit);
            if hovered {
                self.pill(r, p.btn_hover);
            }
            if !key.is_empty() && r.width > label_w + key_w {
                let width = r.width - key_w;
                let text = columns(&mut r, width);
                self.center(text, label, p.ink, Secondary);
                self.pill(r, p.chrome_bar);
                self.center(r, key, p.muted, ScaleBadge);
            } else {
                self.center(r, label, if hovered { p.accent } else { p.ink }, Secondary);
            }
        }
    }

    fn field(&mut self, r: Rect, value: &str, caret: usize) -> Option<(u16, u16)> {
        let p = self.ctx.palette;
        let [x, y, w, h] = self.px(r);
        self.ctx
            .surf
            .fill_rounded_rect([x, y, w, h], 5., p.chrome_bg);
        self.ctx.surf.fill_rect([x, y + h - 2., w, 2.], p.accent);
        let mut editor = Editor::new(false);
        editor.caret = caret;
        self.ctx.input_strip(
            &mut editor,
            value,
            r.inner(Margin::new(1, 0)),
            self.area,
            self.cell,
            true,
        )
    }
}

fn toggles(view: &StudioFrameView<'_>) -> (&'static str, &'static str) {
    let theme = match (view.ui.ko, view.ui.dark) {
        (true, true) => "다크",
        (true, false) => "라이트",
        (false, true) => "Dark",
        (false, false) => "Light",
    };
    (theme, if view.ui.ko { "KO" } else { "EN" })
}

pub fn paint_top(view: &StudioFrameView<'_>, ctx: &mut DrawCtx<'_>, hits: &mut HitMap<StudioHit>) {
    use ActionId::*;
    let mut area = view.layout.top;
    if area.is_empty() {
        return;
    }
    let p = view.palette;
    ctx.surf.clear(p.chrome_bg);
    let mut bar = Chrome::new(view, area, ctx, hits);
    let mut title = rows(&mut area, view.layout.title_rows);
    bar.ctx.surf.fill_rect(bar.px(title), p.chrome_bar);
    let badge = columns(&mut title, 7);
    bar.pill(badge, p.accent);
    bar.center(badge, "PPTX", p.chrome_bg, Primary);
    let (theme, lang) = toggles(view);
    let ko = view.ui.ko;
    let quick = [
        (ToggleLang, lang),
        (ToggleTheme, theme),
        (PlayFromStart, if ko { "F5 재생" } else { "F5 Play" }),
        (Save, Save.label(ko)),
        (Redo, Redo.label(ko)),
        (Undo, Undo.label(ko)),
    ];
    for (id, label) in quick {
        let width = bar.width(label, Secondary) + 3;
        if title.width >= width + 6 {
            title.width -= width;
            let r = Rect {
                x: title.right(),
                width,
                ..title
            };
            bar.button(r, StudioHit::Action(id), label, id == PlayFromStart);
        }
    }
    let [x, y, w, h] = bar.px(columns(&mut title, 2));
    bar.ctx.surf.fill_circle(
        x + w / 2.,
        y + h / 2.,
        (w * 0.2).min(h * 0.2),
        if view.dirty { p.dirty_dot } else { p.saved_dot },
    );
    bar.label(title, &view.deck_title, p.ink, Primary);
    if view.layout.ribbon_rows > 0 {
        bar.ribbon(area, view);
    }
    let [_, _, w, h] = bar.px(bar.area);
    bar.ctx.surf.fill_rect([0., h - 1., w, 1.], p.hairline);
}

pub fn paint_status(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    use StudioHit::*;
    let mut area = view.layout.status;
    if area.is_empty() {
        return;
    }
    let p = view.palette;
    ctx.surf.clear(p.chrome_bar);
    let mut bar = Chrome::new(view, area, ctx, hits);
    bar.ctx
        .surf
        .fill_rect([0., 0., bar.px(area)[2], 1.], p.hairline);
    let ko = view.ui.ko;
    let name = if ko { "슬라이드" } else { "Slide" };
    let total = view.deck.slides().len();
    let count = format!(
        "{name} {} / {total}",
        (view.active_slide_index + 1).min(total)
    );
    let width = bar.width(&count, Secondary) + 3;
    bar.center(columns(&mut area, width), &count, p.ink_soft, Secondary);
    let (theme, lang) = toggles(view);
    let zoom = format!("{:.0}%", view.ui.zoom * 100.);
    for (width, label, hit) in [
        (5, lang, Some(StatusLang)),
        (8, theme, Some(StatusTheme)),
        (6, if ko { "맞춤" } else { "Fit" }, Some(StatusZoomFit)),
        (4, "+", Some(StatusZoomIn)),
        (7, zoom.as_str(), None),
        (4, "−", Some(StatusZoomOut)),
        (10, if ko { "F5 재생" } else { "F5 Play" }, Some(StatusPlay)),
    ] {
        if area.width >= width {
            area.width -= width;
            let r = Rect {
                x: area.right(),
                width,
                ..area
            };
            if let Some(hit) = hit {
                bar.button(
                    r,
                    hit,
                    label,
                    hit == StatusPlay || (hit == StatusZoomFit && view.ui.zoom_fit),
                );
            } else {
                bar.center(r, label, p.ink, Secondary);
            }
        }
    }
    if !view.status_label().is_empty() {
        let width = bar.width(view.status_label(), Secondary).saturating_add(3);
        let layout = columns(&mut area, width);
        bar.pill(layout, p.ctx_soft);
        bar.center(layout, view.status_label(), p.ctx_accent, Secondary);
    }
}

// DrawCtx ties its surface borrow to the underlying pixel buffer. Give only
// small text controls a local buffer so the caller can freely reborrow its slot.
pub(super) struct Slot<'a, 'pixels> {
    pub area: Rect,
    pub surf: &'a mut PixelSurface<'pixels>,
    pub fonts: &'a mut FontSystem,
    pub swash: &'a mut SwashCache,
    pub hits: &'a mut HitMap<StudioHit>,
}

impl Slot<'_, '_> {
    pub fn tile(
        &mut self,
        view: &StudioFrameView<'_>,
        area: Rect,
        draw: impl FnOnce(&mut Chrome<'_, '_>),
    ) {
        let [x, y, w, h] = cell_pixels(area, self.area, view.cell_px);
        let Some(mut pix) = tiny_skia::Pixmap::new(w as u32, h as u32) else {
            return;
        };
        let mut surf = PixelSurface::new(pix.data_mut(), w as u32, h as u32);
        let mut ctx = DrawCtx {
            surf: &mut surf,
            palette: &view.palette,
            fonts: self.fonts,
            swash: self.swash,
        };
        draw(&mut Chrome::new(view, area, &mut ctx, self.hits));
        self.surf.draw_pixmap(
            pix.as_ref(),
            tiny_skia::Transform::from_translate(x, y),
            tiny_skia::FilterQuality::Nearest,
            1.,
            None,
        );
    }
}

pub fn paint_canvas_stage(
    view: &StudioFrameView<'_>,
    scene: &SlideScene,
    media: &mut MediaCache,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    surf: &mut PixelSurface<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    let mut area = view.layout.canvas;
    if area.is_empty() {
        return;
    }
    hits.push(area, StudioHit::CanvasStage);
    let p = &view.palette;
    surf.clear(p.desk_bg);
    let vp = view.viewport;
    let [ox, oy, ..] = vp.canvas_px;
    let [x, y, w, h] = vp.slide_rect_px;
    let dst = [x - ox, y - oy, w, h];
    surf.shadow(dst, 0.);
    let [left, top, width, height] = dst.map(f32::round);
    surf.stroke_rounded_rect(
        [left - 0.5, top - 0.5, width + 1., height + 1.],
        0.,
        1.,
        p.paper_border,
    );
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

    if let Some(shape) = scene
        .hit_bounds
        .iter()
        .find(|b| Some(b.shape_id) == view.ui.selected_shape_id)
    {
        // Project all four corners so rotation, flips and group transforms survive.
        let [a, b, c, d, tx, ty] = shape.transform;
        let [x, y, w, h] = shape.local_rect_pt;
        let mut path = PathBuilder::new();
        for (i, (u, v)) in [(x, y), (x + w, y), (x + w, y + h), (x, y + h)]
            .into_iter()
            .enumerate()
        {
            let [px, py] = vp.pt_to_px([a * u + c * v + tx, b * u + d * v + ty]);
            let (px, py) = ((px - ox).round(), (py - oy).round());
            if i == 0 {
                path.move_to(px, py);
            } else {
                path.line_to(px, py);
            }
        }
        path.close();
        if let Some(outline) = path.finish() {
            surf.stroke_path(&outline, 2., p.accent);
        }
    }

    if let EditMode::InlineText {
        is_notes: false,
        label,
        ..
    } = &view.ui.edit_mode
    {
        let mut slot = Slot {
            area,
            surf,
            fonts,
            swash,
            hits,
        };
        let mut strip = rows(&mut area, 2);
        slot.tile(view, strip, |bar| {
            bar.ctx.surf.clear(p.surface_elevated);
            let width = (bar.width(label, Secondary) + 3).min(strip.width / 3);
            bar.center(columns(&mut strip, width), label, p.accent, Secondary);
            let at = view.draft.floor_char_boundary(view.editor.caret);
            let start = view.draft[..at].rfind('\n').map_or(0, |i| i + 1);
            let line = view.draft[start..].split('\n').next().unwrap_or_default();
            if let Some((x, y)) = bar.field(strip, line, at - start) {
                let [x, y, _, h] = bar.px(Rect::new(x, y, 1, strip.height));
                bar.ctx.surf.fill_rect([x, y + 3., 2., h - 6.], p.accent);
            }
        });
    }
}

/// Paint over the full workspace. Palette item hits carry original action indices.
pub fn paint_modal_overlay(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) -> Option<(u16, u16)> {
    use EditMode::*;
    let ko = view.ui.ko;
    let mode = &view.ui.edit_mode;
    let (title, height) = match mode {
        OpenPath => (ActionId::OpenDeck.label(ko), 7),
        InsertPicturePath => (ActionId::InsertPicture.label(ko), 7),
        InsertLinkUrl => (ActionId::InsertHyperlink.label(ko), 7),
        SaveAs => (ActionId::SaveAs.label(ko), 7),
        Confirm(spec) => (spec.title.as_str(), 8),
        Palette(state) => (state.title.as_str(), 17),
        Help => (ActionId::OpenHelp.label(ko), 18),
        _ => return None,
    };
    let area = view.layout.top.union(view.layout.status);
    if area.is_empty() {
        return None;
    }
    let p = view.palette;
    let mut bar = Chrome::new(view, area, ctx, hits);
    bar.register(area, StudioHit::ModalBackdrop);
    bar.ctx.surf.fill_rect(bar.px(area), [0, 0, 0, 105]);
    let card = centered_modal_rect(area, 68, height);
    let rect = bar.px(card);
    bar.ctx.surf.shadow(rect, 10.);
    bar.ctx
        .surf
        .fill_rounded_rect(rect, 10., p.surface_elevated);
    bar.ctx
        .surf
        .stroke_rounded_rect(rect, 10., 1., p.popover_border);
    let mut body = card.inner(Margin::new(2, 1));
    let mut header = rows(&mut body, 2);
    let title_width = header.width.saturating_sub(5);
    bar.label(columns(&mut header, title_width), title, p.ink, Primary);
    bar.center(header, "Esc", p.muted, ScaleBadge);
    match mode {
        OpenPath | SaveAs | InsertPicturePath | InsertLinkUrl => {
            let cursor = bar.field(rows(&mut body, 1), view.draft, view.editor.caret);
            bar.label(
                body,
                if ko {
                    "Enter로 확인"
                } else {
                    "Enter to confirm"
                },
                p.muted,
                Secondary,
            );
            return cursor;
        }
        Confirm(spec) => {
            bar.label(rows(&mut body, 2), &spec.summary, p.ink_soft, Primary);
            let width = body.width.min(26) / 2;
            let gap = body.width - 2 * width;
            columns(&mut body, gap);
            for (yes, label) in [
                (false, if ko { "취소" } else { "Cancel" }),
                (true, if ko { "확인" } else { "Confirm" }),
            ] {
                bar.button(
                    columns(&mut body, width),
                    StudioHit::ModalConfirm(yes),
                    label,
                    yes,
                );
            }
        }
        Palette(state) => {
            let field = rows(&mut body, 1);
            let cursor = bar.field(field, &state.query, state.query.len());
            if state.query.is_empty() {
                bar.label(
                    field.inner(Margin::new(2, 0)),
                    if ko {
                        "검색어 입력…"
                    } else {
                        &state.placeholder
                    },
                    p.muted,
                    Secondary,
                );
            }
            let indices = state.filtered_indices();
            let offset = selection_offset(state.selected, indices.len(), body.height.into(), 0);
            if indices.is_empty() {
                bar.label(
                    rows(&mut body, 1),
                    if ko {
                        "검색 결과 없음"
                    } else {
                        "No matches"
                    },
                    p.muted,
                    Secondary,
                );
            }
            for (pos, i) in indices
                .into_iter()
                .enumerate()
                .skip(offset)
                .take(body.height.into())
            {
                let entry = &state.entries[i];
                let row = rows(&mut body, 1);
                let hit = StudioHit::ModalItem(i);
                bar.register(row, hit);
                if pos == state.selected || Some(hit) == bar.hover {
                    bar.pill(
                        row,
                        if pos == state.selected {
                            p.accent_soft
                        } else {
                            p.btn_hover
                        },
                    );
                }
                bar.command_row(row, &entry.label, &entry.shortcut);
            }
            return cursor;
        }
        Help => {
            use ActionId::*;
            for id in [
                OpenPalette,
                OpenDeck,
                Save,
                Undo,
                NewSlide,
                EditTitle,
                EditNotes,
                PlayFromStart,
                PlayFromCurrent,
                ToggleTextUi,
                ToggleLang,
                ZoomFit,
            ] {
                let meta = actions::meta(id);
                bar.command_row(rows(&mut body, 1), meta.label(ko), meta.shortcut);
            }
        }
        _ => unreachable!(),
    }
    None
}

impl Chrome<'_, '_> {
    fn command_row(&mut self, mut row: Rect, label: &str, shortcut: &str) {
        let p = self.ctx.palette;
        columns(&mut row, 1);
        let width = row.width.saturating_sub(13);
        self.label(columns(&mut row, width), label, p.ink, Secondary);
        self.center(row, shortcut, p.muted, ScaleBadge);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{
        session::DeckSession,
        studio::{
            filmstrip::{paint_left, ThumbnailCache},
            notes_pane::paint_notes,
            SlideViewport, StudioApp, StudioFonts, StudioLayout,
        },
    };
    use bitefoundry_tui_chrome::ConfirmSpec;
    use StudioHit::*;

    pub const AREA: Rect = Rect::new(3, 5, 144, 43);

    pub fn draw(
        view: &StudioFrameView<'_>,
        fonts: &mut StudioFonts,
        area: Rect,
        paint: impl FnOnce(&mut DrawCtx<'_>, &mut HitMap<StudioHit>),
    ) -> (HitMap<StudioHit>, Vec<Rgba>) {
        // PixelSurface requires a nonempty buffer even when a slot is collapsed.
        let (w, h) = (
            u32::from(area.width * 10).max(1),
            u32::from(area.height * 20).max(1),
        );
        let mut pixels = vec![[0; 4]; (w * h) as usize];
        let mut hits = HitMap::new();
        let mut surf = PixelSurface::new(pixels.as_flattened_mut(), w, h);
        let mut ctx = DrawCtx {
            surf: &mut surf,
            palette: &view.palette,
            fonts: &mut fonts.fonts,
            swash: &mut fonts.swash,
        };
        paint(&mut ctx, &mut hits);
        if area.is_empty() {
            assert!(hits.entries().is_empty());
            assert!(pixels.iter().all(|p| *p == [0; 4]));
        } else {
            assert!(pixels.iter().any(|p| *p != pixels[0]));
            for &(r, _) in hits.entries() {
                assert_eq!(area.intersection(r), r);
            }
        }
        (hits, pixels)
    }

    fn stage(view: &StudioFrameView<'_>, scene: &SlideScene, fonts: &mut StudioFonts) -> Vec<Rgba> {
        let (hits, pixels) = draw(view, fonts, view.layout.canvas, |ctx, hits| {
            paint_canvas_stage(
                view,
                scene,
                &mut MediaCache::new(),
                ctx.fonts,
                ctx.swash,
                ctx.surf,
                hits,
            );
        });
        if !view.layout.canvas.is_empty() {
            assert_eq!(hits.entries(), &[(view.layout.canvas, CanvasStage)]);
        }
        pixels
    }

    #[test]
    fn slots_use_local_pixels_and_absolute_hits() -> anyhow::Result<()> {
        let mut fonts = StudioFonts::default();
        for (session, ko) in [
            (DeckSession::blank()?, false),
            (DeckSession::open("tests/fixtures/deck_kr.pptx")?, true),
        ] {
            let mut app = StudioApp::new(session, ko, false);
            let id = app.current_slide_id().unwrap();
            let scene = SlideScene::build(app.session.deck(), id, &mut fonts.fonts)?;
            let mut thumbs = ThumbnailCache::new();
            for dark in [false, true] {
                app.ui.dark = dark;
                for area in [AREA, Rect::ZERO] {
                    let layout = StudioLayout::compute(area, &app.ui);
                    app.layout = layout;
                    app.viewport = SlideViewport::compute(
                        layout.canvas,
                        (10, 20),
                        scene.width_pt,
                        scene.height_pt,
                        1.,
                        true,
                    );
                    let view = app.frame_view();
                    let (top, _) = draw(&view, &mut fonts, layout.top, |ctx, h| {
                        paint_top(&view, ctx, h)
                    });
                    let (status, _) = draw(&view, &mut fonts, layout.status, |ctx, h| {
                        paint_status(&view, ctx, h)
                    });
                    let (notes, _) = draw(&view, &mut fonts, layout.notes, |ctx, h| {
                        assert_eq!(paint_notes(&view, ctx, h), None)
                    });
                    let (left, _) = draw(&view, &mut fonts, layout.left, |ctx, h| {
                        paint_left(
                            &view,
                            &mut thumbs,
                            &mut MediaCache::new(),
                            ctx.fonts,
                            ctx.swash,
                            ctx.surf,
                            h,
                        );
                    });
                    let canvas = stage(&view, &scene, &mut fonts);
                    if area.is_empty() {
                        continue;
                    }
                    assert!(canvas
                        .iter()
                        .any(|p| *p != view.palette.desk_bg && p[3] == 255));
                    for tab in RibbonTabId::ALL {
                        assert!(top.find_rect(|t| *t == RibbonTab(tab)).is_some());
                    }
                    let strip_y = layout.top.y + layout.title_rows + 1;
                    let buttons: Vec<_> = top
                        .entries()
                        .iter()
                        .filter(|(r, _)| r.y == strip_y)
                        .map(|(_, t)| *t)
                        .collect();
                    assert_eq!(
                        buttons,
                        actions::tab_actions(app.ui.active_tab)
                            .map(|m| Action(m.id))
                            .collect::<Vec<_>>()
                    );
                    for hit in [
                        StatusPlay,
                        StatusZoomIn,
                        StatusZoomOut,
                        StatusZoomFit,
                        StatusLang,
                        StatusTheme,
                    ] {
                        assert!(status.find_rect(|t| *t == hit).is_some());
                    }
                    for hit in [
                        FilmstripToggle,
                        FilmstripSlide(id),
                        Action(ActionId::ToggleNotesPane),
                        Action(ActionId::OpenHelp),
                    ] {
                        assert!(left.find_rect(|t| *t == hit).is_some());
                    }
                    assert_eq!(
                        notes.hit(layout.notes.x, layout.notes.y),
                        Some(NotesDivider)
                    );
                    assert_eq!(
                        notes.hit(layout.notes.x, layout.notes.y + 1),
                        Some(NotesArea)
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn shape_projection_and_inline_strip() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        app.perform_action(ActionId::InsertTextBox);
        app.layout = StudioLayout::compute(AREA, &app.ui);
        let mut fonts = StudioFonts::default();
        let scene = SlideScene::build(
            app.session.deck(),
            app.ui.selected_slide_id,
            &mut fonts.fonts,
        )?;
        app.viewport = SlideViewport::compute(
            app.layout.canvas,
            (10, 20),
            scene.width_pt,
            scene.height_pt,
            0.8,
            false,
        );
        let editing = stage(&app.frame_view(), &scene, &mut fonts);
        app.cancel_inline_edit();
        let selected = stage(&app.frame_view(), &scene, &mut fonts);
        assert_eq!(selected[0], app.palette().desk_bg);
        assert_ne!(editing[0], selected[0]);
        let [_, _, _, _, x, y] = scene.hit_bounds.last().unwrap().transform;
        let [px, py] = app.viewport.pt_to_px([x, y]);
        let [ox, oy, w, _] = app.viewport.canvas_px;
        let i = (py - oy).round() as usize * w as usize + (px - ox).round() as usize + 3;
        assert_eq!(selected[i], app.palette().accent);
        app.ui.selected_shape_id = None;
        assert_ne!(stage(&app.frame_view(), &scene, &mut fonts)[i], selected[i]);
        Ok(())
    }

    #[test]
    fn modal_inputs_and_filtered_actions() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(true, false)?;
        let mut fonts = StudioFonts::default();
        app.layout = StudioLayout::compute(AREA, &app.ui);
        app.draft = "경로".into();
        app.editor.caret = app.draft.len();
        app.perform_action(ActionId::OpenPalette);
        let EditMode::Palette(state) = &mut app.ui.edit_mode else {
            unreachable!()
        };
        state.handle_paste("F6");
        for mode in [
            app.ui.edit_mode.clone(),
            EditMode::OpenPath,
            EditMode::SaveAs,
            EditMode::Confirm(ConfirmSpec::standard("삭제", "삭제할까요?")),
            EditMode::Help,
        ] {
            app.ui.edit_mode = mode;
            let view = app.frame_view();
            let mut cursor = None;
            let (hits, _) = draw(&view, &mut fonts, AREA, |ctx, h| {
                cursor = paint_modal_overlay(&view, ctx, h)
            });
            assert_eq!(hits.hit(AREA.x, AREA.y), Some(ModalBackdrop));
            match &app.ui.edit_mode {
                EditMode::Palette(_) => {
                    assert!(cursor.is_some());
                    assert!(hits
                        .find_rect(|t| *t == ModalItem(ActionId::ToggleTextUi as usize))
                        .is_some());
                }
                EditMode::Confirm(_) => {
                    for yes in [false, true] {
                        assert!(hits.find_rect(|t| *t == ModalConfirm(yes)).is_some());
                    }
                    assert!(cursor.is_none());
                }
                EditMode::Help => assert!(cursor.is_none()),
                _ => assert_eq!(cursor.unwrap().0, centered_modal_rect(AREA, 68, 7).x + 7),
            }
        }
        Ok(())
    }
}
