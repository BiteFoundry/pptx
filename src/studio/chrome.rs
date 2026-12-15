//! Each surface starts at its slot's origin. Mouse and cursor coordinates stay absolute.
use super::{
    actions, icons::paint_action_icon, ActionId, DrawerKind, EditMode, RibbonPopover, RibbonTabId,
    StudioFrameView, StudioHit,
};
use crate::render::{render_scene_to_surface, MediaCache, SlideScene};
use bitefoundry_pixel_ui::{
    cell_pixels, ui_font_px, DrawCtx, PixelHitCollector, PixelSurface, PxRect, Rgba, UiFontRole,
};
use bitefoundry_pptx::{builtin_themes, BulletSpec, ShapeKind, TextStyle};
use bitefoundry_tui_chrome::{centered_modal_rect, selection_offset, Editor, ToastLevel};
use bitefoundry_tui_mouse::HitMap;
use cosmic_text::{Attrs, FontSystem, SwashCache};
use ratatui::layout::{Margin, Rect};
use unicode_width::UnicodeWidthStr;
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

fn trailing(row: &mut Rect, width: u16) -> Rect {
    let width = width.min(row.width);
    row.width -= width;
    Rect {
        x: row.right(),
        width,
        ..*row
    }
}

pub(super) fn pane_active(view: &StudioFrameView<'_>, id: ActionId) -> bool {
    use ActionId::*;
    let kind = match id {
        ToggleFilesDrawer => DrawerKind::Files,
        ToggleFormatDrawer => DrawerKind::Format,
        ToggleReviewDrawer => DrawerKind::Review,
        ToggleAuditDrawer => DrawerKind::Audit,
        ToggleNotesPane => return view.ui.notes_open,
        ToggleFilmstrip => {
            return view.layout.left.width > view.layout.rail_cols
                || view.layout.filmstrip_overlay.is_some()
        }
        ToggleTextUi => return view.text_ui,
        _ => return false,
    };
    view.right_drawer.is_some_and(|d| d.kind == kind)
}

pub(super) fn selected_style(view: &StudioFrameView<'_>) -> Option<TextStyle> {
    let (mut style, run) = if let Some(d) = &view.manip.text_draft {
        let at = d.plain.floor_char_boundary(view.editor.caret);
        let p = d.plain[..at].matches('\n').count();
        let run = d
            .run_boundaries
            .iter()
            .rev()
            .find(|(start, _)| *start < at || *start == 0);
        (
            d.paragraph_styles.get(p)?.clone(),
            run.map(|(_, r)| r.clone()),
        )
    } else {
        let id = view.ui.selected_shape_id?;
        let shape = super::selected_shape(view.deck.shapes(view.ui.selected_slide_id).ok()?, id)?;
        let p = match shape.kind {
            ShapeKind::Shape {
                text: Some(text), ..
            } => text.paragraphs.into_iter().next()?,
            ShapeKind::GraphicFrame(bitefoundry_pptx::GraphicFrameKind::Table(t)) => {
                let (_, r, c) = view.ui.table_cell.unwrap_or_default();
                t.rows
                    .get(r)?
                    .cells
                    .get(c)?
                    .text
                    .paragraphs
                    .first()?
                    .clone()
            }
            _ => return None,
        };
        (p.style, p.runs.into_iter().next().map(|r| r.style))
    };
    if let Some(r) = run {
        style.bold = r.bold.or(style.bold);
        style.italic = r.italic.or(style.italic);
        style.underline = r.underline.or(style.underline);
        style.size_100pt = r.size_100pt.or(style.size_100pt);
    }
    Some(style)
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

    pub(super) fn pill(&mut self, r: Rect, color: Rgba) {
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
        for tab in RibbonTabId::ALL {
            let label = tab.label(ko);
            let width = self.width(label, Secondary) + if area.width < 100 { 2 } else { 4 };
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

        use ActionId::*;
        let style = if view.ui.active_tab == RibbonTabId::Home {
            selected_style(view).unwrap_or_default()
        } else {
            TextStyle::default()
        };
        let size = style
            .size_100pt
            .map(|sz| format!("{:.0}", sz as f32 / 100.));
        let mut buttons = Vec::new();
        let mut total = 0;
        for (group_index, group) in actions::ribbon_groups(view.ui.active_tab)
            .iter()
            .enumerate()
        {
            for (i, &id) in group.actions.iter().enumerate() {
                let separator = group_index > 0 && i == 0;
                let menu = matches!(
                    id,
                    LayoutGallery
                        | ThemeGallery
                        | ShapeGallery
                        | ArrangeMenu
                        | FontFamily
                        | FontSize
                        | TextColor
                        | ShapeFill
                );
                let label = match id {
                    ToggleBold | ToggleItalic | ToggleUnderline | TextColor | ShapeFill
                    | ToggleBullets | CycleAlign => "",
                    FontSize => size.as_deref().unwrap_or(""),
                    _ => id.label(ko),
                };
                let width = if label.is_empty() {
                    4
                } else {
                    self.width(label, Secondary) + if id == FontSize { 2 } else { 4 }
                } + u16::from(menu) * 2;
                total += width + u16::from(separator);
                buttons.push((id, label, width, menu, separator));
            }
        }
        if total > area.width {
            let more = trailing(&mut area, 4);
            self.button(
                more,
                StudioHit::RibbonOverflow,
                "⋯",
                view.ui.active_popover == Some(RibbonPopover::Overflow),
            );
        }
        for (id, label, width, menu, separator) in buttons {
            if width + u16::from(separator) > area.width {
                break;
            }
            if separator {
                let [x, y, w, h] = self.px(columns(&mut area, 1));
                self.ctx
                    .surf
                    .fill_rect([(x + w / 2.).floor(), y + h * 0.18, 1., h * 0.64], p.border);
            }
            let r = columns(&mut area, width);
            let active = match id {
                ToggleBold => style.bold == Some(true),
                ToggleItalic => style.italic == Some(true),
                ToggleUnderline => style.underline.as_deref().is_some_and(|u| u != "none"),
                ToggleBullets => matches!(
                    style.bullet,
                    Some(BulletSpec::Char(_) | BulletSpec::AutoNum { .. })
                ),
                CycleAlign => style.align.is_some(),
                _ => pane_active(view, id),
            };
            self.action(r, id, label, menu, active, true);
        }
    }

    fn action(
        &mut self,
        mut r: Rect,
        id: ActionId,
        label: &str,
        menu: bool,
        active: bool,
        enabled: bool,
    ) {
        let p = self.ctx.palette;
        let hit = StudioHit::Action(id);
        let hovered = enabled && self.hover == Some(hit);
        if enabled {
            self.register(r, hit);
        }
        if active || hovered {
            self.pill(r, if active { p.accent_soft } else { p.btn_hover });
        }
        let ink = if !enabled {
            p.subtle
        } else if active || hovered {
            p.accent
        } else {
            p.ink
        };
        if menu {
            let [x, y, w, h] = self.px(trailing(&mut r, 2));
            let (x, y) = (x + w * 0.4, y + h * 0.5);
            for dx in [-3., 3.] {
                self.ctx
                    .surf
                    .draw_line([x + dx, y - 1.], [x, y + 2.], 1.5, ink);
            }
        }
        if label.is_empty() {
            paint_action_icon(self.ctx.surf, self.px(r), id, ink);
        } else if id == ActionId::FontSize {
            self.center(r, label, ink, Secondary);
        } else {
            let icon = columns(&mut r, 3);
            paint_action_icon(self.ctx.surf, self.px(icon), id, ink);
            self.label(r, label, ink, Secondary);
        }
    }

    pub(super) fn input(
        &mut self,
        view: &StudioFrameView<'_>,
        r: Rect,
        value: &str,
        caret: usize,
    ) -> Option<(u16, u16)> {
        if r.is_empty() {
            return None;
        }
        // Keep the editor's cell boundaries while using the same upright face as labels.
        let mut cursor = Editor::new(view.editor.hangul);
        cursor.caret = caret;
        let start = cursor.scroll_start(value, r.width);
        let prefix = &value[start..value.floor_char_boundary(caret)];
        let (x, y) = (r.x + (prefix.width() as u16).min(r.width - 1), r.y);
        let mut field = r;
        let line = ratatui::text::Line::raw(&value[start..]);
        for glyph in line.styled_graphemes(ratatui::style::Style::default()) {
            let width = glyph.symbol.width() as u16;
            if width > field.width {
                break;
            }
            let [left, top, w, h] = self.px(columns(&mut field, width));
            let px = self.size(Primary);
            let advance = self.ctx.measure_text(glyph.symbol, px, Attrs::new());
            let pad = ((w - advance) / 2.).floor().max(0.);
            let size = if advance > w {
                px * (w - 0.5) / advance
            } else {
                px
            };
            self.ctx.draw_text(
                glyph.symbol,
                [left + pad, top, w - pad, h],
                size,
                view.palette.ink,
                Attrs::new(),
            );
        }
        if let Some(pre) = view
            .preedit
            .as_deref()
            .filter(|s| value[..value.floor_char_boundary(caret)].ends_with(s))
        {
            let width = (pre.width() as u16).min(x - r.x);
            let [x, y, w, h] = self.px(Rect::new(x - width, y, width, 1));
            self.ctx
                .surf
                .fill_rect([x, y + h - 3., w, 2.], view.palette.accent);
        }
        Some((x, y))
    }

    pub(super) fn field(
        &mut self,
        view: &StudioFrameView<'_>,
        r: Rect,
        value: &str,
        caret: usize,
    ) -> Option<(u16, u16)> {
        let p = view.palette;
        self.ctx.surf.fill_rounded_rect(self.px(r), 5., p.chrome_bg);
        self.ctx
            .surf
            .stroke_rounded_rect(self.px(r), 5., 1., p.border_strong);
        let input = r.inner(Margin::new(1, 0));
        if !matches!(
            view.ui.edit_mode,
            EditMode::InlineText {
                shape_id: Some(_),
                ..
            }
        ) {
            self.register(input, StudioHit::ModalInput);
        }
        self.input(view, input, value, caret)
    }

    pub(super) fn card(&mut self, card: Rect, dim: bool) {
        self.register(self.area, StudioHit::ModalBackdrop);
        self.register(card, StudioHit::ModalCard);
        if dim {
            self.ctx.surf.fill_rect(self.px(self.area), [0, 0, 0, 105]);
        }
        let rect = self.px(card);
        let p = self.ctx.palette;
        self.ctx.surf.shadow(rect, 10.);
        self.ctx
            .surf
            .fill_rounded_rect(rect, 10., p.surface_elevated);
        self.ctx
            .surf
            .stroke_rounded_rect(rect, 10., 1., p.popover_border);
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
    for (id, enabled) in [(Save, true), (Undo, view.can_undo), (Redo, view.can_redo)] {
        bar.action(columns(&mut title, 4), id, "", false, false, enabled);
    }
    let ko = view.ui.ko;
    for (id, label) in [
        (PlayFromStart, if ko { "F5 재생" } else { "F5 Play" }),
        (ToggleFormatDrawer, ToggleFormatDrawer.label(ko)),
    ] {
        let width = bar.width(label, Secondary) + 4;
        if title.width >= width + 6 {
            bar.action(
                trailing(&mut title, width),
                id,
                label,
                false,
                id == PlayFromStart || pane_active(view, id),
                true,
            );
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
    let compact = area.width < 85;
    let play = if compact {
        "F5"
    } else if ko {
        "F5 재생"
    } else {
        "F5 Play"
    };
    let text = if compact {
        "F6"
    } else if ko {
        "F6 텍스트"
    } else {
        "F6 Text"
    };
    // A point at 100% occupies 96 / 72 logical pixels, including in Fit mode.
    let base_scale = 96. / 72.;
    let zoom = format!("{:.0}%", view.viewport.scale_px_per_pt / base_scale * 100.);
    for (label, hit) in [
        (lang, Some(StatusLang)),
        (theme, Some(StatusTheme)),
        (if ko { "맞춤" } else { "Fit" }, Some(StatusZoomFit)),
        ("+", Some(StatusZoomIn)),
        (&zoom, None),
        ("−", Some(StatusZoomOut)),
        (play, Some(StatusPlay)),
        (text, Some(Action(ActionId::ToggleTextUi))),
    ] {
        let width = bar.width(label, Secondary) + 2;
        if area.width < width + 6 {
            continue;
        }
        let r = trailing(&mut area, width);
        if let Some(hit) = hit {
            bar.button(r, hit, label, hit == StatusZoomFit && view.ui.zoom_fit);
        } else {
            bar.center(r, label, p.ink, Secondary);
        }
    }
    let layout = if view.active_layout_name.is_empty() {
        ActionId::LayoutGallery.label(ko)
    } else {
        super::text_ui::layout_label(&view.active_layout_name, ko)
    };
    let width = (bar.width(layout, Secondary) + 3).min(if view.toast.is_some() {
        area.width / 2
    } else {
        area.width
    });
    bar.button(columns(&mut area, width), StatusLayout, layout, true);
    if let Some((message, level)) = &view.toast {
        let (bg, ink) = match (level, view.ui.dark) {
            (ToastLevel::Error, false) => (0xfee2e2ff_u32, 0x991b1bff_u32),
            (ToastLevel::Error, true) => (0x551d25ff, 0xffb4b4ff),
            (ToastLevel::Warning, false) => (0xfef3c7ff, 0x92400eff),
            (ToastLevel::Warning, true) => (0x503410ff, 0xffd580ff),
            (ToastLevel::Success, false) => (0xdcfce7ff, 0x166534ff),
            (ToastLevel::Success, true) => (0x123d2aff, 0x86efacff),
            (ToastLevel::Info, _) => (u32::from_be_bytes(p.accent_soft), u32::from_be_bytes(p.ink)),
        };
        let width = bar.width(message, Secondary) + 3;
        let toast = columns(&mut area, width);
        bar.pill(toast, bg.to_be_bytes());
        bar.center(
            toast.inner(Margin::new(1, 0)),
            message,
            ink.to_be_bytes(),
            Secondary,
        );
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
            if let Some((x, y)) = bar.field(view, strip, line, at - start) {
                let [x, y, _, h] = bar.px(Rect::new(x, y, 1, strip.height));
                bar.ctx.surf.fill_rect([x, y + 3., 2., h - 6.], p.accent);
            }
        });
    }
}

pub(super) fn font_sizes(view: &StudioFrameView<'_>) -> (Vec<u32>, usize) {
    let mut sizes: Vec<_> = [10, 12, 14, 16, 18, 20, 24, 28, 32, 36, 44, 54, 66]
        .into_iter()
        .map(|pt| pt * 100)
        .collect();
    let current = selected_style(view)
        .and_then(|s| s.size_100pt)
        .unwrap_or(1800);
    let index = sizes.binary_search(&current).unwrap_or_else(|i| {
        sizes.insert(i, current);
        i
    });
    (sizes, index)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Action(ActionId),
    Layout(usize),
    Theme(usize),
    Color(Option<[u8; 3]>),
    Font(String),
    FontSize(u32),
}

fn font_grid(area: Rect) -> (u16, u16) {
    let width = 25;
    (width, (area.width.saturating_sub(2) / width).max(1))
}

fn overflow_items(view: &StudioFrameView<'_>, hits: &HitMap<StudioHit>) -> Vec<Choice> {
    let strip = view.layout.top.y + view.layout.title_rows + 1;
    actions::tab_actions(view.ui.active_tab)
        .filter(|m| {
            !hits
                .entries()
                .iter()
                .any(|(r, h)| r.y == strip && *h == StudioHit::Action(m.id))
        })
        .map(|m| Choice::Action(m.id))
        .collect()
}

/// Dispatch against the same hit map and font database used for the frame.
/// Layout and theme indices refer directly to deck.layouts() and builtin_themes().
pub(super) fn popover_items(
    view: &StudioFrameView<'_>,
    hits: &HitMap<StudioHit>,
    fonts: Option<&FontSystem>,
) -> Vec<Choice> {
    use ActionId::*;
    use RibbonPopover as Menu;
    let Some(menu) = view.ui.active_popover else {
        return vec![];
    };
    let actions: &[ActionId] = match menu {
        Menu::LayoutGallery => return (0..view.deck.layouts().len()).map(Choice::Layout).collect(),
        Menu::ThemeGallery => return (0..builtin_themes().len()).map(Choice::Theme).collect(),
        Menu::ShapeGallery => &[
            InsertRect,
            InsertRoundRect,
            InsertEllipse,
            InsertArrow,
            InsertConnector,
        ],
        Menu::ArrangeMenu => &[
            BringToFront,
            BringForward,
            SendBackward,
            SendToBack,
            GroupShapes,
            UngroupShapes,
            AlignLeft,
            AlignCenter,
            AlignRight,
            AlignTop,
            AlignMiddle,
            AlignBottom,
        ],
        Menu::ContextMenu {
            slide_index: Some(_),
            ..
        } => &[
            NewSlide,
            DuplicateSlide,
            DeleteSlide,
            ToggleSlideHidden,
            MoveSlideUp,
            MoveSlideDown,
            LayoutGallery,
            PlayFromCurrent,
        ],
        Menu::ContextMenu { .. } => &[
            Cut,
            Copy,
            Paste,
            BringToFront,
            SendToBack,
            GroupShapes,
            UngroupShapes,
            ToggleFormatDrawer,
        ],
        Menu::Overflow => return overflow_items(view, hits),
        Menu::PasteSpecialMenu => &[Paste],
        Menu::TableGridPicker { .. } | Menu::TableStylePicker => return vec![],
        Menu::FontSizePicker => {
            return font_sizes(view)
                .0
                .into_iter()
                .map(Choice::FontSize)
                .collect()
        }
        Menu::ColorPicker(_) => {
            let colors = [
                0x202124u32,
                0xffffff,
                0xd24726,
                0xc00000,
                0xffc000,
                0x70ad47,
                0x008575,
                0x4472c4,
                0x203864,
                0x7030a0,
            ];
            return colors
                .into_iter()
                .map(|rgb| {
                    let [_, r, g, b] = rgb.to_be_bytes();
                    Choice::Color(Some([r, g, b]))
                })
                .chain([Choice::Color(None)])
                .collect();
        }
        Menu::FontPicker => {
            let curated = [
                "Aptos",
                "Arial",
                "Calibri",
                "Georgia",
                "Malgun Gothic",
                "Noto Sans CJK KR",
                "Times New Roman",
            ];
            let Some(fonts) = fonts else {
                return curated
                    .into_iter()
                    .map(|f| Choice::Font(f.into()))
                    .collect();
            };
            let names = fonts
                .db()
                .faces()
                .filter_map(|face| face.families.first().map(|(name, _)| name.as_str()))
                .filter(|name| !curated.contains(name))
                .collect::<std::collections::BTreeSet<_>>();
            let area = view.layout.top.union(view.layout.status);
            let (_, cols) = font_grid(area);
            let slots = usize::from(cols) * usize::from(area.height.saturating_sub(2));
            return curated
                .into_iter()
                .chain(names)
                .take(slots)
                .map(|name| Choice::Font(name.to_owned()))
                .collect();
        }
    };
    actions.iter().copied().map(Choice::Action).collect()
}

pub(super) fn paint_popover(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    use super::ColorTarget;
    use RibbonPopover as Menu;
    let Some(menu) = view.ui.active_popover else {
        return;
    };
    let top = view.layout.top;
    let area = top.union(view.layout.status);
    let items = popover_items(view, hits, Some(ctx.fonts));
    if area.is_empty() || items.is_empty() {
        return;
    }
    let mut bar = Chrome::new(view, area, ctx, hits);
    let p = view.palette;
    let ko = view.ui.ko;
    let below = |id| {
        let x = bar
            .hits
            .find_rect(|h| *h == StudioHit::Action(id))
            .map_or(top.x, |r| r.x);
        (x, top.bottom())
    };
    let (x, y) = match menu {
        Menu::LayoutGallery => below(ActionId::LayoutGallery),
        Menu::ThemeGallery => below(ActionId::ThemeGallery),
        Menu::ShapeGallery => below(ActionId::ShapeGallery),
        Menu::ArrangeMenu => below(ActionId::ArrangeMenu),
        Menu::FontPicker => below(ActionId::FontFamily),
        Menu::FontSizePicker => below(ActionId::FontSize),
        Menu::ColorPicker(ColorTarget::Text) => below(ActionId::TextColor),
        Menu::ColorPicker(ColorTarget::Fill) => below(ActionId::ShapeFill),
        Menu::ColorPicker(ColorTarget::Outline) => below(ActionId::ShapeOutline),
        Menu::ContextMenu { x, y, .. } => (x, y),
        Menu::Overflow => (top.right(), top.bottom()),
        Menu::TableGridPicker { .. } => below(ActionId::InsertTable),
        Menu::TableStylePicker => below(ActionId::TableStyleGallery),
        Menu::PasteSpecialMenu => below(ActionId::PasteSpecial),
    };
    let (cell_w, preferred_cols, cell_h) = match menu {
        Menu::LayoutGallery => (26, 3, 3),
        Menu::ThemeGallery => (32, 1, 2),
        Menu::FontSizePicker => (7, 1, 1),
        Menu::FontPicker => {
            let (width, cols) = font_grid(area);
            (width, cols, 1)
        }
        Menu::ColorPicker(_) => (6, 6, 2),
        Menu::ShapeGallery => (28, 1, 2),
        _ => (28, 1, 1),
    };
    let n = items.len();
    let max_cols = (area.width.saturating_sub(2) / cell_w).max(1);
    let cols = usize::from(preferred_cols.min(max_cols)).min(n) as u16;
    let row_count = n.div_ceil(cols as usize);
    let height = area.height.saturating_sub(2);
    let row_h = cell_h.min((height as usize / row_count).max(1) as u16);
    let w = (cols * cell_w + 2).min(area.width);
    let h = (row_count * row_h as usize + 2).min(area.height as usize) as u16;
    let card = Rect::new(
        x.clamp(area.x, area.right() - w),
        y.clamp(area.y, area.bottom() - h),
        w,
        h,
    );
    bar.card(card, false);
    let mut grid = card.inner(Margin::new(1, 1));
    let offset = selection_offset(
        view.ui.popover_selected / cols as usize,
        row_count,
        (grid.height / row_h) as usize,
        0,
    );
    for (row_index, chunk) in items.chunks(cols as usize).enumerate().skip(offset) {
        if grid.is_empty() {
            break;
        }
        let mut row = rows(&mut grid, row_h);
        for (col, item) in chunk.iter().enumerate() {
            let i = row_index * cols as usize + col;
            let mut r = columns(&mut row, cell_w);
            let hit = if matches!(menu, Menu::ContextMenu { .. }) {
                StudioHit::ContextMenuItem(i)
            } else {
                StudioHit::PopoverItem(i)
            };
            bar.register(r, hit);
            if view.ui.popover_selected == i || bar.hover == Some(hit) {
                bar.pill(r, p.accent_soft_hover);
            }
            match item {
                Choice::Action(id) => {
                    if matches!(menu, Menu::ShapeGallery | Menu::Overflow) {
                        let icon = columns(&mut r, 4);
                        paint_action_icon(bar.ctx.surf, bar.px(icon), *id, p.accent);
                    }
                    bar.label(r.inner(Margin::new(1, 0)), id.label(ko), p.ink, Secondary);
                }
                Choice::FontSize(sz) => {
                    bar.center(r, &(*sz as f32 / 100.).to_string(), p.ink, Secondary)
                }
                Choice::Font(name) => bar.label(r.inner(Margin::new(1, 0)), name, p.ink, Secondary),
                Choice::Color(Some([red, green, blue])) => {
                    let [x, y, w, h] = bar.px(r.inner(Margin::new(1, 0)));
                    let rect = [x, y + h * 0.1, w, h * 0.8];
                    bar.ctx
                        .surf
                        .fill_rounded_rect(rect, 4., [*red, *green, *blue, 255]);
                    bar.ctx
                        .surf
                        .stroke_rounded_rect(rect, 4., 1., p.border_strong);
                }
                Choice::Color(None) => {
                    let label = match (menu, ko) {
                        (Menu::ColorPicker(ColorTarget::Text), true) => "자동",
                        (Menu::ColorPicker(ColorTarget::Text), false) => "Auto",
                        (_, true) => "없음",
                        _ => "None",
                    };
                    bar.center(r, label, p.ink, Secondary);
                }
                Choice::Layout(index) => {
                    let layout = &view.deck.layouts()[*index];
                    let preview = columns(&mut r, 9);
                    let [x, y, w, h] = bar.px(preview);
                    let pad = 4_f32.min(w.min(h) / 5.);
                    let rect = [x + pad, y + pad, w - pad * 2., h - pad * 2.];
                    bar.ctx.surf.fill_rounded_rect(rect, 2., p.chrome_bg);
                    bar.ctx
                        .surf
                        .stroke_rounded_rect(rect, 2., 1., p.border_strong);
                    let size = &view.deck.summary().slide_size;
                    let sx = rect[2] / size.cx_emu.max(1) as f32;
                    let sy = rect[3] / size.cy_emu.max(1) as f32;
                    for t in layout
                        .placeholders
                        .iter()
                        .filter_map(|ph| ph.effective_xfrm.or(ph.raw_xfrm))
                    {
                        let x = (t.off_x as f32 * sx).clamp(0., rect[2]);
                        let y = (t.off_y as f32 * sy).clamp(0., rect[3]);
                        let w = (t.ext_cx as f32 * sx).min(rect[2] - x);
                        let h = (t.ext_cy as f32 * sy).min(rect[3] - y);
                        bar.ctx.surf.stroke_rounded_rect(
                            [rect[0] + x, rect[1] + y, w, h],
                            1.,
                            1.,
                            p.accent,
                        );
                    }
                    bar.label(
                        r,
                        layout
                            .name
                            .as_deref()
                            .or(layout.kind.as_deref())
                            .unwrap_or("—"),
                        p.ink,
                        Secondary,
                    );
                }
                Choice::Theme(index) => {
                    let (name, xml) = builtin_themes()[*index];
                    let [x, y, w, h] = bar.px(columns(&mut r, 14));
                    // The built-in DrawingML palettes put six accents after dk1/lt1/dk2/lt2.
                    for (i, s) in xml.split("srgbClr val=\"").skip(5).take(6).enumerate() {
                        if let Ok(rgb) = u32::from_str_radix(&s[..6], 16) {
                            let rect = [x + i as f32 * w / 6., y + h * 0.22, w / 6. - 2., h * 0.56];
                            bar.ctx.surf.fill_rounded_rect(
                                rect,
                                2.,
                                ((rgb << 8) | 255).to_be_bytes(),
                            );
                        }
                    }
                    bar.label(r, name, p.ink, Secondary);
                }
            }
        }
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
    if matches!(mode, Normal | InlineText { .. }) {
        paint_popover(view, ctx, hits);
        return None;
    }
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
    let card = centered_modal_rect(area, 68, height);
    bar.card(card, true);
    let mut body = card.inner(Margin::new(2, 1));
    let mut header = rows(&mut body, 2);
    let title_width = header.width.saturating_sub(5);
    bar.label(columns(&mut header, title_width), title, p.ink, Primary);
    bar.center(header, "Esc", p.muted, ScaleBadge);
    match mode {
        OpenPath | SaveAs | InsertPicturePath | InsertLinkUrl => {
            let cursor = bar.field(view, rows(&mut body, 1), view.draft, view.editor.caret);
            let prompt = match (mode, ko) {
                (InsertPicturePath, true) => "그림 파일 경로 입력 · Enter로 삽입",
                (InsertPicturePath, false) => "Enter an image path · Enter to insert",
                (InsertLinkUrl, true) => "링크 주소 입력 (https://…) · Enter로 삽입",
                (InsertLinkUrl, false) => "Enter a URL (https://…) · Enter to insert",
                (_, true) => "파일 경로 입력 · Enter로 확인",
                (_, false) => "Enter a file path · Enter to confirm",
            };
            bar.label(body, prompt, p.muted, Secondary);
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
            let cursor = bar.field(view, field, &state.query, view.editor.caret);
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
            let primary = [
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
            ];
            let rest = actions::ACTIONS
                .iter()
                .filter(|a| !a.shortcut.is_empty() && !primary.contains(&a.id));
            for meta in primary
                .into_iter()
                .map(actions::meta)
                .chain(rest)
                .skip(view.ui.help_scroll)
            {
                let id = meta.id;
                let row = rows(&mut body, 1);
                if row.is_empty() {
                    break;
                }
                let hit = StudioHit::ModalItem(id as usize);
                bar.register(row, hit);
                if bar.hover == Some(hit) {
                    bar.pill(row, p.btn_hover);
                }
                bar.command_row(row, meta.label(ko), meta.shortcut);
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
                    check_ribbon(&view, &top);
                    for hit in [
                        StatusPlay,
                        StatusLayout,
                        Action(ActionId::ToggleTextUi),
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

    fn check_ribbon(view: &StudioFrameView<'_>, hits: &HitMap<StudioHit>) {
        let strip_y = view.layout.top.y + view.layout.title_rows + 1;
        let visible = hits.entries().iter().filter_map(|(r, h)| match h {
            Action(id) if r.y == strip_y => {
                assert!(r.width >= 4, "{id:?} {r:?}");
                Some(Choice::Action(*id))
            }
            _ => None,
        });
        let hidden = overflow_items(view, hits);
        let overflow = hits.find_rect(|h| *h == RibbonOverflow);
        assert_eq!(overflow.is_some(), !hidden.is_empty());
        if let Some(r) = overflow {
            assert_eq!((r.right(), r.width), (view.layout.top.right(), 4));
        }
        assert!(visible
            .chain(hidden)
            .eq(actions::tab_actions(view.ui.active_tab).map(|m| Choice::Action(m.id))));
    }

    #[test]
    fn natural_width_buttons_and_overflow_on_every_tab() -> anyhow::Result<()> {
        use std::collections::HashMap;
        let mut app = StudioApp::blank(false, false)?;
        let mut fonts = StudioFonts::default();
        for ko in [true, false] {
            app.ui.ko = ko;
            for tab in RibbonTabId::ALL {
                app.ui.active_tab = tab;
                let mut widths = HashMap::new();
                for (w, h) in [(160, 45), (144, 43), (120, 36), (80, 24)] {
                    app.layout = StudioLayout::compute(Rect::new(3, 2, w, h), &app.ui);
                    let v = app.frame_view();
                    let (hits, _) =
                        draw(&v, &mut fonts, v.layout.top, |ctx, h| paint_top(&v, ctx, h));
                    check_ribbon(&v, &hits);
                    for (r, hit) in hits.entries() {
                        if r.y == v.layout.top.y {
                            assert!(!matches!(
                                hit,
                                Action(
                                    ActionId::Undo
                                        | ActionId::Redo
                                        | ActionId::ToggleLang
                                        | ActionId::ToggleTheme
                                )
                            ));
                        } else if let Action(id) = hit {
                            assert_eq!(*widths.entry(*id).or_insert(r.width), r.width);
                        }
                    }
                    if w == 80 && tab == RibbonTabId::Home {
                        assert!(hits.find_rect(|h| *h == RibbonOverflow).is_some());
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn home_reflects_live_formatting_and_history() -> anyhow::Result<()> {
        use ActionId::*;
        let mut app = StudioApp::blank(false, false)?;
        app.layout = StudioLayout::compute(AREA, &app.ui);
        let mut fonts = StudioFonts::default();
        app.ui.selected_shape_id = Some(7);
        app.manip.text_draft = Some(crate::studio::InPlaceTextDraft {
            shape_id: 7,
            paragraph_styles: vec![TextStyle {
                bullet: Some(BulletSpec::Char("•".into())),
                ..Default::default()
            }],
            run_boundaries: vec![(
                0,
                TextStyle {
                    bold: Some(true),
                    italic: Some(true),
                    underline: Some("sng".into()),
                    ..Default::default()
                },
            )],
            ..Default::default()
        });
        let mut view = app.frame_view();
        view.can_undo = true;
        let (hits, pixels) = draw(&view, &mut fonts, view.layout.top, |ctx, h| {
            paint_top(&view, ctx, h)
        });
        assert!(hits.find_rect(|h| *h == Action(Undo)).is_some());
        assert!(hits.find_rect(|h| *h == Action(Redo)).is_none());
        let sample = |id| {
            let r = hits.find_rect(|h| *h == Action(id)).unwrap();
            pixels[usize::from((r.y - AREA.y) * 20 + 10) * usize::from(AREA.width * 10)
                + usize::from((r.x - AREA.x) * 10 + 4)]
        };
        for id in [ToggleBold, ToggleItalic, ToggleUnderline, ToggleBullets] {
            assert_ne!(sample(id), sample(CycleAlign));
        }
        Ok(())
    }

    #[test]
    fn toast_severity_changes_without_displacing_layout() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(true, false)?;
        let mut fonts = StudioFonts::default();
        app.layout = StudioLayout::compute(Rect::new(3, 4, 80, 24), &app.ui);
        for dark in [true, false] {
            app.ui.dark = dark;
            let mut v = app.frame_view();
            let mut colors = std::collections::HashSet::new();
            let mut badge = None;
            for level in [
                ToastLevel::Error,
                ToastLevel::Warning,
                ToastLevel::Success,
                ToastLevel::Info,
            ] {
                v.toast = Some(("저장".into(), level));
                let (hits, pixels) = draw(&v, &mut fonts, v.layout.status, |ctx, h| {
                    paint_status(&v, ctx, h)
                });
                let r = hits.find_rect(|h| *h == StatusLayout).unwrap();
                assert_eq!(*badge.get_or_insert(r), r);
                let pixel = pixels[10 * 800 + usize::from(r.right() - v.layout.status.x) * 10 + 5];
                assert!(colors.insert(pixel));
                match level {
                    ToastLevel::Error => assert!(pixel[0] > pixel[1]),
                    ToastLevel::Warning => assert!(pixel[0] > pixel[1] && pixel[1] > pixel[2]),
                    ToastLevel::Success => assert!(pixel[1] > pixel[0]),
                    ToastLevel::Info => assert_eq!(
                        pixel,
                        pixels[10 * 800 + usize::from(r.x - v.layout.status.x) * 10 + 5]
                    ),
                }
            }
        }
        Ok(())
    }

    #[test]
    fn popover_hit_order_matches_dispatch() -> anyhow::Result<()> {
        use RibbonPopover as Menu;
        let mut app = StudioApp::blank(false, false)?;
        let mut fonts = StudioFonts::default();
        let area = Rect::new(1, 3, 80, 24);
        app.layout = StudioLayout::compute(area, &app.ui);
        for menu in [
            Menu::LayoutGallery,
            Menu::ThemeGallery,
            Menu::ShapeGallery,
            Menu::ArrangeMenu,
            Menu::FontPicker,
            Menu::FontSizePicker,
            Menu::ColorPicker(crate::studio::ColorTarget::Fill),
            Menu::Overflow,
            Menu::ContextMenu {
                x: 5,
                y: 9,
                slide_index: Some(0),
            },
            Menu::ContextMenu {
                x: 80,
                y: 26,
                slide_index: None,
            },
        ] {
            app.ui.active_popover = Some(menu);
            let v = app.frame_view();
            let (hits, _) = draw(&v, &mut fonts, area, |ctx, h| {
                paint_top(&v, ctx, h);
                paint_modal_overlay(&v, ctx, h);
            });
            let choices = popover_items(&v, &hits, Some(&fonts.fonts));
            let card = hits.find_rect(|h| *h == ModalCard).unwrap();
            assert_eq!(hits.hit(card.x, card.y), Some(ModalCard));
            assert_eq!(hits.hit(area.x, area.y), Some(ModalBackdrop));
            match menu {
                Menu::ShapeGallery | Menu::ThemeGallery => assert_eq!(choices.len(), 5),
                Menu::ColorPicker(_) => assert_eq!(choices.len(), 11),
                Menu::ArrangeMenu => assert_eq!(choices.len(), 12),
                Menu::ContextMenu { x: 5, y: 9, .. } => assert_eq!((card.x, card.y), (5, 9)),
                Menu::FontPicker => assert!(choices.len() >= 7),
                Menu::FontSizePicker => assert_eq!(choices.len(), 13),
                _ => assert!(!choices.is_empty()),
            }
            let context = matches!(menu, Menu::ContextMenu { .. });
            for i in 0..choices.len() {
                let hit = if context {
                    ContextMenuItem(i)
                } else {
                    PopoverItem(i)
                };
                let r = hits.find_rect(|h| *h == hit).unwrap();
                assert_eq!(hits.hit(r.x, r.y), Some(hit));
                assert_eq!(r.intersection(card), r);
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
        let view = app.frame_view();
        let (_, overlay) = draw(&view, &mut fonts, view.layout.canvas, |ctx, hits| {
            crate::studio::canvas_edit::paint_canvas_stage(
                &view,
                &scene,
                &mut MediaCache::new(),
                ctx.fonts,
                ctx.swash,
                ctx.surf,
                hits,
            );
        });
        assert_eq!(overlay[i], app.palette().accent);
        assert_ne!(selected[i], overlay[i]);
        app.ui.selected_shape_id = None;
        assert_eq!(stage(&app.frame_view(), &scene, &mut fonts), selected);
        Ok(())
    }

    #[test]
    fn hangul_preedit_uses_the_draft_once_and_underlines_the_caret_prefix() -> anyhow::Result<()> {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut fonts = StudioFonts::default();
        for action in [ActionId::OpenDeck, ActionId::EditNotes, ActionId::ExportPdf] {
            let mut app = StudioApp::blank(true, false)?;
            app.perform_action(action);
            app.layout = StudioLayout::compute(AREA, &app.ui);
            app.draft = "경로".into();
            app.editor.caret = app.draft.len();
            app.draft.push('Z');
            for c in "gks".chars() {
                let k = KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
                if action == ActionId::ExportPdf {
                    crate::studio::export_dialog::key(&mut app, k);
                } else {
                    app.editor.edit(&mut app.draft, k, true);
                }
            }
            let view = app.frame_view();
            assert_eq!(view.preedit.as_deref(), Some("한"));
            assert_eq!(view.draft, "경로한Z");
            let notes = action == ActionId::EditNotes;
            let area = if notes { view.layout.notes } else { AREA };
            let mut cursor = None;
            let (hits, pixels) = draw(&view, &mut fonts, area, |ctx, h| {
                cursor = match &view.ui.edit_mode {
                    EditMode::Export(state) => {
                        crate::studio::export_dialog::paint(&view, state, ctx, h)
                    }
                    EditMode::InlineText { .. } => paint_notes(&view, ctx, h),
                    _ => paint_modal_overlay(&view, ctx, h),
                };
            });
            let (x, y) = cursor.unwrap();
            if notes {
                assert_eq!(hits.hit(area.x + 2, area.y), Some(NotesSave));
            } else {
                assert_eq!(hits.hit(x, y), Some(ModalInput));
            }
            let end = usize::from((y - area.y) * 20 + 17) * usize::from(area.width * 10)
                + usize::from((x - area.x) * 10);
            assert!(pixels[end - 20..end]
                .iter()
                .all(|&c| c == view.palette.accent));
            assert_ne!(pixels[end], view.palette.accent);
        }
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
            EditMode::InsertLinkUrl,
            EditMode::InsertPicturePath,
            EditMode::Export(Default::default()),
            EditMode::SaveAs,
            EditMode::Confirm(ConfirmSpec::standard("삭제", "삭제할까요?")),
            EditMode::Help,
        ] {
            app.ui.edit_mode = mode;
            let view = app.frame_view();
            let mut cursor = None;
            let (hits, _) = draw(&view, &mut fonts, AREA, |ctx, h| {
                cursor = if let EditMode::Export(state) = &view.ui.edit_mode {
                    crate::studio::export_dialog::paint(&view, state, ctx, h)
                } else {
                    paint_modal_overlay(&view, ctx, h)
                }
            });
            assert_eq!(hits.hit(AREA.x, AREA.y), Some(ModalBackdrop));
            let card = hits.find_rect(|t| *t == ModalCard).unwrap();
            assert_eq!(hits.hit(card.x, card.y), Some(ModalCard));
            if let Some((x, y)) = cursor {
                assert_eq!(hits.hit(x, y), Some(ModalInput));
            }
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
                EditMode::Help => {
                    assert!(cursor.is_none());
                    assert!(hits
                        .find_rect(|t| *t == ModalItem(ActionId::PlayFromStart as usize))
                        .is_some());
                }
                EditMode::Export(_) => assert!(cursor.is_some()),
                _ => assert_eq!(cursor.unwrap().0, centered_modal_rect(AREA, 68, 7).x + 7),
            }
        }
        Ok(())
    }
}
