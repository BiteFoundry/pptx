//! Live slide previews shared by the docked drawer and its narrow-screen overlay.
use super::{
    chrome::{columns, pane_active, rows, Chrome, Slot},
    icons::paint_action_icon,
    ActionId, StudioFrameView, StudioHit, ViewMode,
};
use crate::render::{
    raster::{render_slide_pixmap, studio_media_key},
    MediaCache,
};
use bitefoundry_pixel_ui::{
    cell_pixels, PixelHitCollector, PixelSurface,
    UiFontRole::{ScaleBadge, Secondary},
};
use bitefoundry_pptx::PptxDeck;
use bitefoundry_tui_mouse::HitMap;
use cosmic_text::{FontSystem, SwashCache};
use ratatui::layout::{Margin, Rect};
use std::{collections::VecDeque, sync::Arc};
use tiny_skia::{FilterQuality, Pixmap, Transform};

const CAPACITY: usize = 64;
type ThumbnailKey = (u64, u32, u32, u32);

#[derive(Default)]
pub struct ThumbnailCache {
    entries: VecDeque<(ThumbnailKey, Arc<Pixmap>)>,
    hits: usize,
}

impl ThumbnailCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.hits = 0;
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn cache_hits(&self) -> usize {
        self.hits
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Key dimensions and caller-owned raster resources"
    )]
    pub fn get_or_render(
        &mut self,
        deck: &PptxDeck,
        deck_epoch: u64,
        slide_id: u32,
        w_px: u32,
        h_px: u32,
        fonts: &mut FontSystem,
        swash: &mut SwashCache,
        media: &mut MediaCache,
    ) -> Option<Arc<Pixmap>> {
        self.get_or_render_with_media(
            deck,
            deck_epoch,
            deck.package().revision() | (1u64 << 63),
            slide_id,
            w_px,
            h_px,
            fonts,
            swash,
            media,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Key dimensions, media epoch key and caller-owned raster resources"
    )]
    pub(super) fn get_or_render_with_media(
        &mut self,
        deck: &PptxDeck,
        deck_epoch: u64,
        media_key: u64,
        slide_id: u32,
        w_px: u32,
        h_px: u32,
        fonts: &mut FontSystem,
        swash: &mut SwashCache,
        media: &mut MediaCache,
    ) -> Option<Arc<Pixmap>> {
        let key = (deck_epoch, slide_id, w_px, h_px);
        if let Some(pix) = self.get_cached(key) {
            return Some(pix);
        }
        let pix = Arc::new(
            render_slide_pixmap(deck, slide_id, media_key, w_px, h_px, fonts, swash, media).ok()?,
        );
        if self.len() == CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back((key, pix.clone()));
        Some(pix)
    }

    /// A cached thumbnail, promoted to most recently used; never renders.
    pub(super) fn get_cached(&mut self, key: ThumbnailKey) -> Option<Arc<Pixmap>> {
        let i = self.entries.iter().position(|(k, _)| *k == key)?;
        let pix = self.entries.remove(i)?.1;
        self.hits += 1;
        self.entries.push_back((key, pix.clone()));
        Some(pix)
    }
}

pub fn paint_left(
    view: &StudioFrameView<'_>,
    thumbs: &mut ThumbnailCache,
    media: &mut MediaCache,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    surf: &mut PixelSurface<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    paint_left_budgeted(view, thumbs, media, fonts, swash, surf, hits, None);
}

/// Like [`paint_left`], rendering at most `budget` missing thumbnails.
/// Returns whether a thumbnail is still pending.
#[expect(clippy::too_many_arguments, reason = "plus a budget")]
pub(super) fn paint_left_budgeted(
    view: &StudioFrameView<'_>,
    thumbs: &mut ThumbnailCache,
    media: &mut MediaCache,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    surf: &mut PixelSurface<'_>,
    hits: &mut HitMap<StudioHit>,
    budget: Option<usize>,
) -> bool {
    let mut area = view.layout.left;
    if area.is_empty() {
        return false;
    }
    let p = &view.palette;
    surf.clear(p.chrome_rail);
    let mut slot = Slot {
        area,
        surf,
        hits,
        fonts,
        swash,
    };
    let rail = columns(&mut area, view.layout.rail_cols);
    let [_, _, w, h] = cell_pixels(rail, slot.area, view.cell_px);
    slot.tile(view, rail, |bar| paint_rail(view, bar, rail));
    slot.surf.fill_rect([w - 1., 0., 1., h], p.hairline);
    let pending = view.ui.filmstrip_open
        && !area.is_empty()
        && if view.ui.view_mode == ViewMode::SlideMaster {
            master_tree(view, &mut slot, area);
            false
        } else {
            strip(view, thumbs, media, &mut slot, area, budget)
        };
    // The divider column is the strip's last one; light its right edge while
    // it is hovered or dragged.
    let drag = view.ui.filmstrip_drag.is_some();
    if let Some(x) = view
        .layout
        .filmstrip_divider_x
        .filter(|_| drag || view.ui.hover == Some(StudioHit::FilmstripDivider))
    {
        let [left, top, w, h] = cell_pixels(
            Rect::new(x, slot.area.y, 1, slot.area.height),
            slot.area,
            view.cell_px,
        );
        let width = if drag { 3. } else { 2. };
        slot.surf
            .fill_rect([left + w - width, top, width, h], p.accent);
    }
    pending
}

fn paint_rail(view: &StudioFrameView<'_>, bar: &mut Chrome<'_, '_>, mut rail: Rect) {
    use ActionId::*;
    let p = view.palette;
    bar.ctx.surf.clear(p.chrome_rail);
    let tools = [
        ToggleFilesDrawer,
        ToggleFilmstrip,
        ToggleNotesPane,
        ToggleFormatDrawer,
        ToggleReviewDrawer,
        ToggleAuditDrawer,
        PlayFromStart,
        ToggleTextUi,
        OpenHelp,
    ];
    let height = if rail.height >= tools.len() as u16 * 2 {
        2
    } else {
        1
    };
    for id in tools {
        if rail.is_empty() {
            break;
        }
        let r = rows(&mut rail, height);
        let hit = if id == ToggleFilmstrip {
            StudioHit::FilmstripToggle
        } else {
            StudioHit::Action(id)
        };
        let active = pane_active(view, id);
        bar.register(r, hit);
        if active || bar.hover == Some(hit) {
            bar.pill(r, if active { p.accent_soft } else { p.btn_hover });
        }
        paint_action_icon(
            bar.ctx.surf,
            bar.px(r),
            id,
            if active { p.accent } else { p.ink_soft },
        );
    }
}

/// The compositor supplies a surface rooted at the overlay rectangle.
pub fn paint_filmstrip_overlay(
    view: &StudioFrameView<'_>,
    thumbs: &mut ThumbnailCache,
    media: &mut MediaCache,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    surf: &mut PixelSurface<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    paint_filmstrip_overlay_budgeted(view, thumbs, media, fonts, swash, surf, hits, None);
}

/// Like [`paint_filmstrip_overlay`] with a thumbnail budget; returns pending.
#[expect(clippy::too_many_arguments, reason = "plus a budget")]
pub(super) fn paint_filmstrip_overlay_budgeted(
    view: &StudioFrameView<'_>,
    thumbs: &mut ThumbnailCache,
    media: &mut MediaCache,
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    surf: &mut PixelSurface<'_>,
    hits: &mut HitMap<StudioHit>,
    budget: Option<usize>,
) -> bool {
    let Some(area) = view.layout.filmstrip_overlay else {
        return false;
    };
    hits.push(area, StudioHit::ModalCard);
    let mut slot = Slot {
        area,
        surf,
        hits,
        fonts,
        swash,
    };
    strip(view, thumbs, media, &mut slot, area, budget)
}

fn strip(
    view: &StudioFrameView<'_>,
    thumbs: &mut ThumbnailCache,
    media: &mut MediaCache,
    slot: &mut Slot<'_, '_>,
    mut area: Rect,
    mut budget: Option<usize>,
) -> bool {
    let mut pending = false;
    let p = view.palette;
    let origin = slot.area;
    let px = |r| cell_pixels(r, origin, view.cell_px);
    let [x, y, w, h] = px(area);
    slot.surf.fill_rect([x, y, w, h], p.chrome_drawer);
    slot.surf.fill_rect([x + w - 1., y, 1., h], p.border);
    let (cw, ch) = (f32::from(view.cell_px.0), f32::from(view.cell_px.1));
    let size = &view.deck.summary().slide_size;
    if size.cx_emu <= 0 || size.cy_emu <= 0 {
        return false;
    }
    let aspect = size.cx_emu as f32 / size.cy_emu as f32;
    let gutter = (view.deck.slides().len().to_string().len() as u16 + 1).max(3);
    let available = w - f32::from(gutter + 1) * cw;
    let tw = available.min((h - ch).max(ch) * aspect).floor();
    let th = (tw / aspect).round();
    if !(tw >= 1. && th >= 1.) {
        return false;
    }
    let card_rows = (th / ch).ceil() as u16 + 1;
    let mut insertion = None;
    let feedback = view
        .ui
        .drag_reorder
        .as_ref()
        .and_then(|d| d.active_feedback())
        .filter(|f| f.valid);
    for slide in view.deck.slides().iter().skip(view.ui.filmstrip_scroll) {
        if area.is_empty() {
            break;
        }
        let id = slide.slide_id;
        let section = view
            .deck
            .sections()
            .iter()
            .enumerate()
            .find(|(_, s)| s.slide_ids.contains(&id));
        let collapsed = section.is_some_and(|(_, s)| view.ui.collapsed_sections.contains(&s.id));
        if let Some((i, section)) = section.filter(|(_, s)| {
            s.slide_ids.first() == Some(&id) || slide.index == view.ui.filmstrip_scroll
        }) {
            let header = rows(&mut area, 1);
            slot.tile(view, header, |bar| {
                bar.ctx.surf.clear(p.chrome_bar);
                let chevron = Rect {
                    width: 2.min(header.width),
                    ..header
                };
                bar.register(header, StudioHit::SectionHeader(i));
                bar.register(chevron, StudioHit::SectionToggle(i));
                paint_chevron(bar.ctx.surf, bar.px(chevron), !collapsed, p.ink_soft);
                let mut text = header.inner(Margin::new(1, 0));
                text.x += 1;
                text.width = text.width.saturating_sub(1);
                bar.label(text, &section.name, p.ink_soft, Secondary);
            });
        }
        if area.is_empty() {
            break;
        }
        if collapsed {
            continue;
        }
        let mut card = rows(&mut area, card_rows);
        let hit = StudioHit::FilmstripSlide(id);
        PixelHitCollector {
            area: card,
            hits: slot.hits,
        }
        .register(card.x, card.right(), hit);
        let rect = px(card);
        if let Some(f) = feedback.filter(|f| *f.position.target() == id) {
            insertion = Some(if f.position.is_after() {
                rect[1] + rect[3] - 3.
            } else {
                rect[1]
            });
        }
        let active = slide.index == view.active_slide_index;
        let chosen = active || view.ui.selected_slide_ids.contains(&id);
        let highlight = if view.ui.hover == Some(hit) {
            Some(p.accent_soft_hover)
        } else {
            chosen.then_some(p.accent_soft)
        };
        if let Some(color) = highlight {
            slot.surf.fill_rect(rect, color);
        }
        let mut index = columns(&mut card, gutter);
        index.height = index.height.min(2);
        slot.tile(view, index, |bar| {
            bar.ctx.surf.clear(p.chrome_drawer);
            if let Some(color) = highlight {
                bar.ctx.surf.fill_rect(bar.px(index), color);
            }
            bar.center(
                index,
                &(slide.index + 1).to_string(),
                if active { p.accent } else { p.muted },
                ScaleBadge,
            );
        });
        let [left, top, ..] = px(card);
        let left = left + ((available - tw) / 2.).floor();
        let top = top + ((f32::from(card_rows) * ch - th) / 2.).floor();
        slot.surf.shadow([left, top, tw, th], 1.);
        let (epoch, size) = (view.slide_epoch(id), (tw as u32, th as u32));
        // Cache hits are free; each miss spends one unit of the budget.
        let pix = match thumbs.get_cached((epoch, id, size.0, size.1)) {
            Some(pix) => Some(pix),
            None if budget == Some(0) => {
                pending = true;
                slot.surf.fill_rect([left, top, tw, th], p.paper_bg);
                None
            }
            None => {
                budget = budget.map(|b| b - 1);
                let (fonts, swash) = (&mut *slot.fonts, &mut *slot.swash);
                thumbs.get_or_render_with_media(
                    view.deck,
                    epoch,
                    studio_media_key(view.session_id, view.media_epoch),
                    id,
                    size.0,
                    size.1,
                    fonts,
                    swash,
                    media,
                )
            }
        };
        if let Some(pix) = pix {
            slot.surf.draw_pixmap(
                pix.as_ref().as_ref(),
                Transform::from_translate(left, top),
                FilterQuality::Nearest,
                1.,
                None,
            );
        }
        if slide.hidden {
            slot.surf.fill_rect([left, top, tw, th], [12, 16, 24, 105]);
            slot.surf
                .draw_line([left, top + th], [left + tw, top], 2., p.badge_amber);
            let badge = Rect::new(card.x + 1, card.y + 1, 2, 1).intersection(card);
            slot.tile(view, badge, |bar| {
                bar.ctx
                    .surf
                    .fill_rounded_rect(bar.px(badge), 4., p.chrome_bar);
                bar.center(badge, "H", p.ink, Secondary);
            });
        }
        let (line, color) = match (active, chosen) {
            (true, _) => (3., p.accent),
            (false, true) => (2., p.accent),
            _ => (1., p.border),
        };
        slot.surf.stroke_rounded_rect(
            [left - line / 2., top - line / 2., tw + line, th + line],
            1.,
            line,
            color,
        );
    }
    if let Some(y) = insertion {
        slot.surf.fill_rect([x + 4., y, w - 8., 3.], p.accent);
    }
    pending
}

/// A disclosure chevron: pointing down when open, right when collapsed.
pub(super) fn paint_chevron(
    surf: &mut PixelSurface<'_>,
    [x, y, w, h]: [f32; 4],
    open: bool,
    color: [u8; 4],
) {
    let (cx, cy) = ((x + w / 2.).round(), (y + h / 2.).round());
    let (a, b, c) = if open {
        ([cx - 4., cy - 2.], [cx, cy + 2.], [cx + 4., cy - 2.])
    } else {
        ([cx - 2., cy - 4.], [cx + 2., cy], [cx - 2., cy + 4.])
    };
    surf.draw_line(a, b, 1.5, color);
    surf.draw_line(b, c, 1.5, color);
}

/// A row of the slide master tree: a master or one of its layouts.
pub(super) struct MasterEntry {
    pub part: String,
    pub layout: bool,
    pub name: String,
    pub kind: Option<String>,
}

/// Each master followed by its layouts; MasterPart hits index this list.
pub(super) fn master_parts(deck: &PptxDeck) -> Vec<MasterEntry> {
    let mut out = vec![];
    for (i, master) in deck.masters().iter().enumerate() {
        out.push(MasterEntry {
            part: master.part_path.clone(),
            layout: false,
            name: master
                .name
                .clone()
                .unwrap_or_else(|| format!("Master {}", i + 1)),
            kind: None,
        });
        for part in &master.layout_parts {
            let info = deck.layouts().iter().find(|l| &l.part_path == part);
            let file = part.rsplit('/').next().unwrap_or(part);
            out.push(MasterEntry {
                part: part.clone(),
                layout: true,
                name: info
                    .and_then(|l| l.name.clone())
                    .unwrap_or_else(|| file.to_string()),
                kind: info.and_then(|l| l.kind.clone()),
            });
        }
    }
    out
}

/// The master view's left pane: masters and their indented layouts.
fn master_tree(view: &StudioFrameView<'_>, slot: &mut Slot<'_, '_>, area: Rect) {
    let p = view.palette;
    let [x, y, w, h] = cell_pixels(area, slot.area, view.cell_px);
    slot.surf.fill_rect([x, y, w, h], p.chrome_drawer);
    slot.surf.fill_rect([x + w - 1., y, 1., h], p.border);
    let entries = master_parts(view.deck);
    let active = entries
        .iter()
        .position(|e| view.ui.master_part.as_ref() == Some(&e.part));
    // Two rows each; the open part always stays in view.
    let shown = usize::from(area.height / 2).max(1);
    let mut start = view.ui.master_scroll.min(entries.len().saturating_sub(1));
    if let Some(a) = active {
        start = start.clamp((a + 1).saturating_sub(shown), a);
    }
    let mut rest = area;
    rest.width = rest.width.saturating_sub(1);
    for (i, entry) in entries.iter().enumerate().skip(start) {
        if rest.height < 2 {
            break;
        }
        let row = rows(&mut rest, 2);
        let hit = StudioHit::MasterPart(i);
        let on = active == Some(i);
        slot.tile(view, row, |bar| {
            bar.register(row, hit);
            bar.ctx.surf.clear(p.chrome_drawer);
            let [_, _, rw, rh] = bar.px(row);
            if on {
                bar.ctx.surf.fill_rect([0., 0., rw, rh], p.accent_soft);
                bar.ctx.surf.fill_rect([0., 0., 3., rh], p.accent);
            } else if bar.hover == Some(hit) {
                bar.ctx
                    .surf
                    .fill_rect([0., 0., rw, rh], p.accent_soft_hover);
            }
            let indent = if entry.layout { 3 } else { 1 };
            let mut text = row;
            text.x += indent.min(text.width);
            text.width = text.width.saturating_sub(indent + 1);
            let name = rows(&mut text, 1);
            let ink = if on { p.accent } else { p.ink };
            bar.label(name, &entry.name, ink, Secondary);
            let kind = match (&entry.kind, entry.layout, view.ui.ko) {
                (Some(kind), _, _) => kind.as_str(),
                (None, false, true) => "마스터",
                (None, false, false) => "Master",
                (None, true, _) => "",
            };
            bar.label(text, kind, p.muted, ScaleBadge);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio::{
        chrome::tests::{draw, AREA},
        StudioApp, StudioFonts, StudioLayout,
    };
    use bitefoundry_pptx::PptxEdit;
    use bitefoundry_tui_mouse::{DragDropState, DropFeedback, DropPosition};

    #[test]
    fn thumbnails_promote_hits_and_evict_the_least_recently_used() -> anyhow::Result<()> {
        let deck = PptxDeck::blank()?;
        let id = deck.slides()[0].slide_id;
        let mut cache = ThumbnailCache::new();
        let mut media = MediaCache::new();
        let mut fonts = StudioFonts::default();
        let mut get = |cache: &mut ThumbnailCache, epoch, w, h| {
            cache
                .get_or_render(
                    &deck,
                    epoch,
                    id,
                    w,
                    h,
                    &mut fonts.fonts,
                    &mut fonts.swash,
                    &mut media,
                )
                .unwrap()
        };
        let first = get(&mut cache, 0, 32, 18);
        assert!(Arc::ptr_eq(&first, &get(&mut cache, 0, 32, 18)));
        assert_eq!(cache.cache_hits(), 1);
        let second = get(&mut cache, 1, 32, 18);
        assert!(!Arc::ptr_eq(&first, &second));
        for epoch in 2..CAPACITY as u64 {
            get(&mut cache, epoch, 32, 18);
        }
        assert!(Arc::ptr_eq(&first, &get(&mut cache, 0, 32, 18)));
        get(&mut cache, 0, 33, 18);
        assert!(Arc::ptr_eq(&first, &get(&mut cache, 0, 32, 18)));
        assert!(!Arc::ptr_eq(&second, &get(&mut cache, 1, 32, 18)));
        assert_eq!(cache.len(), CAPACITY);
        assert_eq!(cache.cache_hits(), 3);
        cache.clear();
        assert!(cache.is_empty());
        Ok(())
    }

    #[test]
    fn hidden_card_drop_feedback_and_scrolled_overlay() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        let mut fonts = StudioFonts::default();
        let mut thumbs = ThumbnailCache::default();
        let mut media = MediaCache::new();
        let mut paint = |app: &StudioApp| {
            let view = app.frame_view();
            let overlay = view.layout.filmstrip_overlay;
            let paint = if overlay.is_some() {
                paint_filmstrip_overlay
            } else {
                paint_left
            };
            draw(
                &view,
                &mut fonts,
                overlay.unwrap_or(view.layout.left),
                |ctx, hits| {
                    paint(
                        &view,
                        &mut thumbs,
                        &mut media,
                        ctx.fonts,
                        ctx.swash,
                        ctx.surf,
                        hits,
                    );
                },
            )
        };
        app.layout = StudioLayout::compute(AREA, &app.ui);
        let first = app.ui.selected_slide_id;
        app.perform_action(ActionId::NewSlide);
        let id = app.ui.selected_slide_id;
        let (hits, visible) = paint(&app);
        assert!(hits
            .find_rect(|h| *h == StudioHit::Action(ActionId::PlayFromStart))
            .is_some());
        assert!(hits
            .find_rect(|h| *h == StudioHit::Action(ActionId::PlayFromCurrent))
            .is_none());
        let target = hits
            .find_rect(|t| *t == StudioHit::FilmstripSlide(id))
            .unwrap();
        app.perform_action(ActionId::ToggleSlideHidden);
        let (_, hidden) = paint(&app);
        let left = app.layout.left;
        let pixel = |x, y| {
            usize::from((y - left.y) * 20) * usize::from(left.width * 10)
                + usize::from((x - left.x) * 10)
        };
        let center = pixel(target.x + target.width / 2, target.y + target.height / 2);
        assert_ne!(hidden[center], visible[center]);
        let mut drag = DragDropState::new();
        drag.begin_pending(first, "1", (target.x, left.y).into());
        drag.on_drag((target.x, target.y).into());
        drag.set_feedback(Some(DropFeedback::valid(
            DropPosition::Before(id),
            target,
            "2",
        )));
        app.ui.drag_reorder = Some(drag);
        let (_, dragging) = paint(&app);
        let line = pixel(target.x + 2, target.y);
        assert_eq!(dragging[line], app.palette().accent);
        assert_ne!(hidden[line], dragging[line]);
        app.ui.drag_reorder = None;
        app.ui.filmstrip_scroll = 1;
        app.ui.compact_filmstrip_open = true;
        app.layout = StudioLayout::compute(Rect::new(2, 1, 80, 24), &app.ui);
        let overlay = app.layout.filmstrip_overlay.unwrap();
        let (hits, _) = paint(&app);
        assert_eq!(
            hits.hit(overlay.x, overlay.bottom() - 1),
            Some(StudioHit::ModalCard)
        );
        assert_eq!(
            hits.hit(overlay.x, overlay.y),
            Some(StudioHit::FilmstripSlide(id))
        );
        assert!(hits
            .find_rect(|t| *t == StudioHit::FilmstripSlide(first))
            .is_none());
        Ok(())
    }

    #[test]
    fn budgeted_thumbnails_fill_in_over_frames_and_survive_other_edits() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        for _ in 0..4 {
            app.perform_action(ActionId::NewSlide);
        }
        app.layout = StudioLayout::compute(Rect::new(0, 0, 144, 80), &app.ui);
        let mut fonts = StudioFonts::default();
        let (mut thumbs, mut media) = (ThumbnailCache::new(), MediaCache::new());
        let mut paint = |app: &StudioApp, thumbs: &mut ThumbnailCache, budget| {
            let view = app.frame_view();
            let mut pending = false;
            draw(&view, &mut fonts, view.layout.left, |ctx, hits| {
                let (fonts, swash, surf) = (&mut *ctx.fonts, &mut *ctx.swash, &mut *ctx.surf);
                pending = paint_left_budgeted(
                    &view, thumbs, &mut media, fonts, swash, surf, hits, budget,
                );
            });
            pending
        };
        assert!(paint(&app, &mut thumbs, Some(2)));
        assert_eq!((thumbs.len(), thumbs.cache_hits()), (2, 0));
        assert!(paint(&app, &mut thumbs, Some(2)));
        assert_eq!((thumbs.len(), thumbs.cache_hits()), (4, 2));
        assert!(!paint(&app, &mut thumbs, Some(2)));
        assert_eq!((thumbs.len(), thumbs.cache_hits()), (5, 6));
        // Hits spend no budget, so an empty one still paints every card.
        assert!(!paint(&app, &mut thumbs, Some(0)));
        assert_eq!((thumbs.len(), thumbs.cache_hits()), (5, 11));
        let [a, b] = [0, 1].map(|i| app.session.deck().slides()[i].slide_id);
        let kept = thumbs
            .entries
            .iter()
            .find(|(k, _)| k.1 == b)
            .cloned()
            .unwrap();
        let hide = PptxEdit::SetSlideHidden {
            slide_id: a,
            hidden: true,
        };
        app.apply_deck_edits(&[hide], None)?;
        assert!(paint(&app, &mut thumbs, Some(0)));
        assert_eq!(thumbs.len(), 5);
        assert!(!paint(&app, &mut thumbs, None));
        assert_eq!(thumbs.len(), 6);
        let same =
            |(k, pix): &(ThumbnailKey, Arc<Pixmap>)| *k == kept.0 && Arc::ptr_eq(pix, &kept.1);
        assert!(thumbs.entries.iter().any(same));
        Ok(())
    }
}
