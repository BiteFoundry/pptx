//! Each surface starts at its slot's origin. Mouse and cursor coordinates stay absolute.
use super::{
    actions, icons::paint_action_icon, input::InputOutcome, ActionId, DrawerKind, EditMode,
    FindMatch, FormatPainterMode, RibbonPopover, RibbonTabId, StudioApp, StudioFrameView,
    StudioHit, TriState,
};
use crate::render::{render_scene_to_surface, MediaCache, SlideScene};
use anyhow::{ensure, Context, Result};
use bitefoundry_pixel_ui::{
    cell_pixels, ui_font_px, DrawCtx, PixelHitCollector, PixelSurface, PxRect, Rgba, UiFontRole,
};
use bitefoundry_pptx::{
    builtin_themes, BulletSpec, ColorSpec, FillSpec, GraphicFrameKind, PptxEdit, ShapeKind,
    TextAlign, TextBody, TextStyle,
};
use bitefoundry_tui_chrome::{centered_modal_rect, selection_offset, Editor, ToastLevel};
use bitefoundry_tui_mouse::HitMap;
use cosmic_text::{Attrs, Family, FontSystem, SwashCache};
use ratatui::{
    crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind},
    layout::{Margin, Rect},
};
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

pub(super) fn trailing(row: &mut Rect, width: u16) -> Rect {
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
        ToggleSnap => return view.ui.snap_enabled,
        FormatPainter => return view.ui.format_painter != FormatPainterMode::Off,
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
        style.latin = r.latin.or(style.latin);
        style.ea = r.ea.or(style.ea);
        style.fill = r.fill.or(style.fill);
    }
    Some(style)
}

fn bool_state(on: bool) -> TriState {
    if on {
        TriState::On
    } else {
        TriState::Off
    }
}

/// The run's own font, not a theme reference such as `+mn-lt`.
fn font_name(style: &TextStyle) -> Option<&str> {
    [&style.latin, &style.ea]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .find(|f| !f.is_empty() && !f.starts_with('+'))
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut short: String = s.chars().take(max.saturating_sub(1)).collect();
    short.push('…');
    short
}

fn srgb(fill: &FillSpec) -> Option<[u8; 3]> {
    match fill {
        FillSpec::Solid(ColorSpec::Srgb(rgb, _)) => Some(*rgb),
        _ => None,
    }
}

fn text_color(view: &StudioFrameView<'_>, style: &TextStyle) -> [u8; 3] {
    style
        .fill
        .as_ref()
        .and_then(srgb)
        .or(view.ui.recent_colors.first().copied())
        .unwrap_or([0xc0, 0, 0])
}

fn selected_node(view: &StudioFrameView<'_>) -> Option<bitefoundry_pptx::ShapeNode> {
    let id = view.ui.selected_shape_id?;
    let shapes = view
        .deck
        .shapes(view.ui.selected_slide_id)
        .unwrap_or_default();
    super::selected_shape(shapes, id)
}

/// Fill and outline of the selected shape, or the default accent pair.
fn shape_colors(view: &StudioFrameView<'_>) -> ([u8; 3], [u8; 3]) {
    let line_color =
        |line: Option<Box<bitefoundry_pptx::LineSpec>>| line.and_then(|l| srgb(&l.fill));
    let (fill, line) = match selected_node(view).map(|s| s.kind) {
        Some(ShapeKind::Shape { fill, line, .. }) => (srgb(&fill), line_color(line)),
        Some(ShapeKind::Picture { line, .. } | ShapeKind::Connector { line, .. }) => {
            (None, line_color(line))
        }
        _ => (None, None),
    };
    (
        fill.unwrap_or([0x44, 0x72, 0xc4]),
        line.unwrap_or([0x20, 0x38, 0x64]),
    )
}

/// Hover help for ribbon commands and tabs: the label and its shortcut.
pub fn tooltip_text(view: &StudioFrameView<'_>) -> Option<String> {
    let ko = view.ui.ko;
    match view.ui.hover? {
        StudioHit::Action(id) => {
            let meta = actions::meta(id);
            let label = match (id, view.undo_label, view.redo_label) {
                (ActionId::Undo, Some(last), _) | (ActionId::Redo, _, Some(last)) => {
                    format!("{}: {last}", meta.label(ko))
                }
                _ => meta.label(ko).to_owned(),
            };
            Some(if meta.shortcut.is_empty() {
                label
            } else {
                format!("{label} ({})", meta.shortcut)
            })
        }
        StudioHit::RibbonTab(tab) => Some(format!("{} (F9 {})", tab.label(ko), tab.keytip())),
        _ => None,
    }
}

/// Status bar slider position for a zoom factor, the inverse of [`zoom_from_slider`].
fn slider_frac(zoom: f32) -> f32 {
    let z = zoom.clamp(0.1, 4.);
    if z <= 1. {
        (z - 0.1) / 0.9 * 0.5
    } else {
        0.5 + (z - 1.) / 3. * 0.5
    }
}

/// Zoom for a click on the status bar slider: 10% at the left end, 100% in the
/// middle and 400% at the right end. Columns next to the middle snap to 100%.
pub fn zoom_from_slider(rect: Rect, col: u16) -> f32 {
    let span = f32::from(rect.width.saturating_sub(1).max(1));
    let frac = (f32::from(col.saturating_sub(rect.x)) / span).clamp(0., 1.);
    if (frac - 0.5).abs() <= 0.06 {
        return 1.;
    }
    let zoom = if frac < 0.5 {
        0.1 + frac / 0.5 * 0.9
    } else {
        1. + (frac - 0.5) / 0.5 * 3.
    };
    zoom.clamp(0.1, 4.)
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

    pub(super) fn width(&mut self, text: &str, role: UiFontRole) -> u16 {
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

    /// Standard tabs, then the selection's contextual tabs in their own tint.
    fn tabs(&mut self, mut row: Rect, view: &StudioFrameView<'_>) {
        let p = self.ctx.palette;
        let ko = view.ui.ko;
        let pad = if row.width < 100 { 2 } else { 4 };
        for tab in RibbonTabId::visible(view.ui.focus_context) {
            let label = tab.label(ko);
            let width = self.width(label, Secondary) + pad;
            let contextual = tab.is_contextual();
            if contextual && width > row.width {
                break;
            }
            let r = columns(&mut row, width);
            let hit = StudioHit::RibbonTab(tab);
            self.register(r, hit);
            let active = view.ui.active_tab == tab;
            let accent = if contextual { p.ctx_accent } else { p.accent };
            let [x, y, w, h] = self.px(r);
            if contextual {
                self.ctx.surf.fill_rect([x, y, w, h], p.ctx_soft);
                self.ctx
                    .surf
                    .fill_rect([x, y + h - 1., w, 1.], p.ctx_accent);
            }
            if self.hover == Some(hit) {
                self.pill(r, p.btn_hover);
            }
            if active {
                self.ctx
                    .surf
                    .fill_rect([x + 2., y + h - 2., w - 4., 2.], accent);
            }
            let ink = if active || contextual {
                accent
            } else {
                p.ink_soft
            };
            self.center(r, label, ink, Secondary);
            if view.ui.keytips_open {
                self.keytip(r, tab.keytip());
            }
        }
    }

    /// A small dark badge in the top right corner of a control.
    fn keytip(&mut self, r: Rect, text: &str) {
        let p = self.ctx.palette;
        let [x, y, w, h] = self.px(r);
        let px = self.size(ScaleBadge);
        let tw = (self.ctx.measure_text(text, px, Attrs::new()) + 6.).min(w);
        let bh = (px * 1.4).min(h);
        let rect = [x + w - tw, y, tw, bh];
        self.ctx.surf.fill_rounded_rect(rect, 3., p.ink);
        self.ctx.draw_text(
            text,
            [rect[0] + 3., rect[1], tw - 3., bh],
            px,
            p.chrome_bg,
            Attrs::new(),
        );
    }

    /// Mixed formatting: a dim outline instead of a filled pill.
    fn mixed(&mut self, r: Rect) {
        let p = self.ctx.palette;
        let [x, y, w, h] = self.px(r);
        let pad = ((h - f32::from(self.cell.1) * 1.4) * 0.5).round().max(1.);
        let rect = [x + 2.5, y + pad + 0.5, w - 5., h - pad * 2. - 1.];
        self.ctx.surf.fill_rounded_rect(rect, h * 0.2, p.btn_hover);
        self.ctx
            .surf
            .stroke_rounded_rect(rect, h * 0.2, 1., p.border_strong);
        let [x, y, w, h] = rect;
        let mut sx = x + 3.;
        while sx < x + w - 2. {
            self.ctx.surf.draw_line(
                [sx, y + h - 2.],
                [(sx + 4.).min(x + w - 2.), y + 2.],
                1.,
                p.border,
            );
            sx += 6.;
        }
    }

    /// A color bar under a color button's icon.
    fn color_bar(&mut self, r: Rect, rgb: [u8; 3]) {
        let [x, y, w, h] = self.px(Rect {
            width: 4.min(r.width),
            ..r
        });
        let [red, green, blue] = rgb;
        self.ctx.surf.fill_rect(
            [x + w * 0.2, y + h - 5., w * 0.6, 3.],
            [red, green, blue, 255],
        );
    }

    fn ribbon(&mut self, mut area: Rect, view: &StudioFrameView<'_>) {
        let ko = view.ui.ko;
        let p = self.ctx.palette;
        let tabs = rows(&mut area, 1);
        self.ctx.surf.fill_rect(self.px(tabs), p.chrome_bar);
        self.tabs(tabs, view);

        use ActionId::*;
        let style = if view.ui.active_tab == RibbonTabId::Home {
            selected_style(view).unwrap_or_default()
        } else {
            TextStyle::default()
        };
        let (sizes, current) = font_sizes(view);
        let size = format!("{} pt", sizes[current] / 100);
        let font = font_name(&style).map(|f| truncate(f, 14));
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
                    FontSize => size.as_str(),
                    FontFamily => font.as_deref().unwrap_or(id.label(ko)),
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
        let draft = view.manip.text_draft.is_some();
        // A live draft knows only its own runs; otherwise trust the selection-wide state.
        let tri = |state: TriState, on: bool| match (draft, state, on) {
            (false, TriState::On | TriState::Mixed, _) => state,
            (_, _, true) => TriState::On,
            _ => TriState::Off,
        };
        let mut tip = 0;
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
            let state = match id {
                ToggleBold => tri(view.bold_state, style.bold == Some(true)),
                ToggleItalic => tri(view.italic_state, style.italic == Some(true)),
                ToggleUnderline => tri(
                    view.underline_state,
                    style.underline.as_deref().is_some_and(|u| u != "none"),
                ),
                ToggleBullets => bool_state(matches!(
                    style.bullet,
                    Some(BulletSpec::Char(_) | BulletSpec::AutoNum { .. })
                )),
                CycleAlign => bool_state(style.align.is_some()),
                _ => bool_state(pane_active(view, id)),
            };
            if state == TriState::Mixed {
                self.mixed(r);
            }
            let active = state == TriState::On;
            if id == FormatPainter && view.ui.format_painter == FormatPainterMode::Locked {
                let [x, y, w, h] = self.px(r);
                self.ctx.surf.stroke_rounded_rect(
                    [x + 2., y + 1., w - 4., h - 2.],
                    h * 0.2,
                    2.,
                    p.accent,
                );
            }
            if id == CycleAlign {
                self.align_button(r, style.align.as_ref(), active);
            } else {
                self.action(r, id, label, menu, active, true);
            }
            match id {
                TextColor => self.color_bar(r, text_color(view, &style)),
                ShapeFill => self.color_bar(r, shape_colors(view).0),
                ShapeOutline => self.color_bar(r, shape_colors(view).1),
                _ => {}
            }
            if view.ui.keytips_open && tip < 9 && r.width >= 4 {
                tip += 1;
                self.keytip(r, &tip.to_string());
            }
        }
    }

    /// The alignment button shows the paragraph's current alignment.
    fn align_button(&mut self, r: Rect, align: Option<&TextAlign>, active: bool) {
        let p = self.ctx.palette;
        let hit = StudioHit::Action(ActionId::CycleAlign);
        self.register(r, hit);
        let hovered = self.hover == Some(hit);
        if active || hovered {
            self.pill(r, if active { p.accent_soft } else { p.btn_hover });
        }
        let ink = if active || hovered { p.accent } else { p.ink };
        let [x, y, w, h] = self.px(r);
        let unit = (w.min(h) / 14.).max(1.);
        let (cx, cy) = (x + w / 2., y + h / 2.);
        for (i, len) in [10., 6., 10., 6.].into_iter().enumerate() {
            let len = if matches!(align, Some(TextAlign::Justified | TextAlign::Distributed)) {
                10.
            } else {
                len
            } * unit;
            let full = 10. * unit;
            let left = match align {
                Some(TextAlign::Center) => cx - len / 2.,
                Some(TextAlign::Right) => cx + full / 2. - len,
                _ => cx - full / 2.,
            };
            let ly = (cy + (i as f32 - 1.5) * 2.5 * unit).round() + 0.5;
            self.ctx
                .surf
                .draw_line([left, ly], [left + len, ly], 1.25, ink);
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

    /// Collapse or expand the ribbon. Points down while collapsed.
    fn chevron(&mut self, r: Rect, collapsed: bool) {
        let p = self.ctx.palette;
        let hit = StudioHit::Action(ActionId::ToggleRibbonCollapse);
        self.register(r, hit);
        if self.hover == Some(hit) {
            self.pill(r, p.btn_hover);
        }
        let [x, y, w, h] = self.px(r);
        let (cx, cy) = (x + w / 2., y + h / 2.);
        let d = (w.min(h) * 0.18).max(2.);
        let dy = if collapsed { d / 2. } else { -d / 2. };
        self.ctx
            .surf
            .draw_line([cx - d, cy - dy], [cx, cy + dy], 1.5, p.ink_soft);
        self.ctx
            .surf
            .draw_line([cx, cy + dy], [cx + d, cy - dy], 1.5, p.ink_soft);
    }

    /// Track, 100% tick and thumb. Cell centers map through [`zoom_from_slider`].
    fn zoom_slider(&mut self, r: Rect, zoom: f32) {
        let p = self.ctx.palette;
        let hit = StudioHit::StatusZoomSlider;
        self.register(r, hit);
        let [x, y, w, h] = self.px(r);
        let cw = f32::from(self.cell.0);
        let (left, right) = (x + cw / 2., x + w - cw / 2.);
        let cy = (y + h / 2.).round();
        let thumb = left + slider_frac(zoom) * (right - left);
        self.ctx
            .surf
            .fill_rect([left, cy - 1., right - left, 2.], p.border_strong);
        self.ctx
            .surf
            .fill_rect([left, cy - 1., thumb - left, 2.], p.accent);
        let mid = ((left + right) / 2.).round();
        self.ctx.surf.fill_rect([mid, cy - 4., 1., 8.], p.ink_soft);
        let radius = if self.hover == Some(hit) { 6. } else { 5. };
        self.ctx.surf.fill_circle(thumb, cy, radius, p.accent);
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
    if title.width > 30 {
        bar.chevron(trailing(&mut title, 3), view.ui.ribbon_collapsed);
    }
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
    for (on, en, ko_label, color, hit) in [
        (
            view.external_changed,
            "CHANGED · F10",
            "외부 변경 · F10",
            p.badge_amber,
            Some(StudioHit::StatusBadgeReload),
        ),
        (view.has_macros, "MACROS", "매크로", p.badge_amber, None),
        (view.is_protected, "PROTECTED", "보호됨", p.badge_blue, None),
        (view.is_signed, "SIGNED", "서명됨", p.badge_blue, None),
        (
            view.read_only,
            "READ-ONLY",
            "읽기 전용",
            p.border_strong,
            None,
        ),
    ] {
        let label = if ko { ko_label } else { en };
        let width = bar.width(label, Secondary) + 3;
        if !on || title.width < width + 16 {
            continue;
        }
        let r = trailing(&mut title, width);
        let ink = if color == p.border_strong {
            p.ink
        } else {
            [255; 4]
        };
        bar.pill(r, color);
        if let Some(hit) = hit {
            bar.register(r, hit);
            if bar.hover == Some(hit) {
                let [x, y, w, h] = bar.px(r);
                bar.ctx.surf.stroke_rounded_rect(
                    [x + 2., y + 1., w - 4., h - 2.],
                    h * 0.2,
                    1.5,
                    p.ink,
                );
            }
        }
        bar.center(r, label, ink, Secondary);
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
    let zoom_value = view.viewport.scale_px_per_pt / base_scale;
    let zoom = format!("{:.0}%", zoom_value * 100.);
    // The language pill switches the UI; the IME pill switches typed letters.
    let ime = if view.ui.ime_hangul { "한" } else { "A" };
    for (label, hit) in [
        (lang, Some(StatusLang)),
        (ime, Some(Action(ActionId::ToggleIme))),
        (theme, Some(StatusTheme)),
        (if ko { "맞춤" } else { "Fit" }, Some(StatusZoomFit)),
        ("+", Some(StatusZoomIn)),
        ("", Some(StatusZoomSlider)),
        ("−", Some(StatusZoomOut)),
        (&zoom, None),
        (play, Some(StatusPlay)),
        (text, Some(Action(ActionId::ToggleTextUi))),
    ] {
        if hit == Some(StatusZoomSlider) {
            if area.width >= 64 {
                let r = trailing(&mut area, 14);
                bar.zoom_slider(r, zoom_value);
            }
            continue;
        }
        let width = bar.width(label, Secondary) + 2;
        if area.width < width + 6 {
            continue;
        }
        let r = trailing(&mut area, width);
        match hit {
            Some(hit) => {
                let active = match hit {
                    StatusZoomFit => view.ui.zoom_fit,
                    Action(ActionId::ToggleIme) => view.ui.ime_hangul,
                    _ => false,
                };
                bar.button(r, hit, label, active);
            }
            None => bar.center(r, label, p.ink, Secondary),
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
    } else if let Some(tip) = tooltip_text(view) {
        // The free middle of the status bar never sits under the pointer's control.
        let width = (bar.width(&tip, Secondary) + 3).min(area.width);
        let r = columns(&mut area, width);
        bar.pill(r, p.surface_elevated);
        bar.center(r.inner(Margin::new(1, 0)), &tip, p.ink_soft, Secondary);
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
            InsertTextBox,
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
        Menu::ContextMenu { .. } => {
            let target = context_target(view).unwrap_or(MenuTarget::Canvas);
            return context_groups(target)
                .iter()
                .flat_map(|group| group.iter())
                .map(|&id| Choice::Action(id))
                .collect();
        }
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
            return color_rows(&view.ui.recent_colors)
                .concat()
                .into_iter()
                .map(|rgb| Choice::Color(Some(rgb)))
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
            let system = fonts
                .map(|fonts| {
                    fonts
                        .db()
                        .faces()
                        .filter_map(|face| face.families.first().map(|(name, _)| name.as_str()))
                        .filter(|name| !curated.contains(name))
                        .collect::<std::collections::BTreeSet<_>>()
                })
                .unwrap_or_default();
            let filter = view.ui.font_filter.to_lowercase();
            return curated
                .into_iter()
                .chain(system)
                .filter(|name| filter.is_empty() || name.to_lowercase().contains(&filter))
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
    let custom = matches!(
        menu,
        Menu::TableGridPicker { .. } | Menu::TableStylePicker | Menu::FontPicker
    );
    if area.is_empty() || (items.is_empty() && !custom) {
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
    match menu {
        Menu::ColorPicker(target) => return color_picker(&mut bar, view, (x, y), &items, target),
        Menu::TableGridPicker { hover } => return table_grid(&mut bar, view, (x, y), hover),
        Menu::TableStylePicker => return table_styles(&mut bar, view, (x, y)),
        Menu::ContextMenu { .. } | Menu::PasteSpecialMenu => {
            return menu_list(&mut bar, view, (x, y), &items, menu)
        }
        Menu::FontPicker => return font_picker(&mut bar, view, (x, y), &items),
        Menu::ShapeGallery => return shape_gallery(&mut bar, view, (x, y), &items),
        _ => {}
    }
    let (cell_w, preferred_cols, cell_h) = match menu {
        Menu::LayoutGallery => (26, 3, 3),
        Menu::ThemeGallery => (32, 1, 2),
        Menu::FontSizePicker => (7, 1, 1),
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

/// Columns of a popover grid, for arrow keys. One means a plain list.
pub fn popover_columns(menu: RibbonPopover) -> usize {
    match menu {
        RibbonPopover::ColorPicker(_) => 10,
        RibbonPopover::ShapeGallery => 6,
        RibbonPopover::LayoutGallery => 3,
        RibbonPopover::TableGridPicker { .. } => 8,
        _ => 1,
    }
}

/// What a context menu was opened on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuTarget {
    Slide,
    Canvas,
    Shape,
    Table,
    Picture,
    Chart,
}

/// The target of the open context menu: a filmstrip slide, or the canvas
/// selection by its kind.
pub fn context_target(view: &StudioFrameView<'_>) -> Option<MenuTarget> {
    let Some(RibbonPopover::ContextMenu { slide_index, .. }) = view.ui.active_popover else {
        return None;
    };
    if slide_index.is_some() {
        return Some(MenuTarget::Slide);
    }
    Some(match selected_node(view).map(|s| s.kind) {
        None => MenuTarget::Canvas,
        Some(ShapeKind::Picture { .. }) => MenuTarget::Picture,
        Some(ShapeKind::GraphicFrame(GraphicFrameKind::Table(_))) => MenuTarget::Table,
        Some(ShapeKind::GraphicFrame(GraphicFrameKind::Chart(_))) => MenuTarget::Chart,
        Some(_) => MenuTarget::Shape,
    })
}

/// Context menu commands, in groups drawn with dividers between them.
pub fn context_groups(target: MenuTarget) -> &'static [&'static [ActionId]] {
    use ActionId::*;
    const CLIP: &[ActionId] = &[Cut, Copy, Paste];
    match target {
        MenuTarget::Slide => &[
            &[NewSlide, DuplicateSlide, DeleteSlide],
            &[ToggleSlideHidden, MoveSlideUp, MoveSlideDown],
            &[LayoutGallery, FormatBackground],
            &[PlayFromCurrent],
        ],
        MenuTarget::Canvas => &[
            &[Paste, PasteSpecial],
            &[NewSlide, LayoutGallery, FormatBackground],
            &[InsertTextBox, InsertPicture],
            &[SelectAll],
        ],
        MenuTarget::Shape => &[
            CLIP,
            &[
                ToggleFormatDrawer,
                EditSizePos,
                InsertHyperlink,
                ToggleReviewDrawer,
            ],
            &[BringToFront, SendToBack, GroupShapes, UngroupShapes],
            &[FlipH, FlipV, Rotate90Cw, ToggleLock],
            &[DeleteSlide],
        ],
        MenuTarget::Table => &[
            CLIP,
            &[
                TableInsertRow,
                TableDeleteRow,
                TableInsertCol,
                TableDeleteCol,
            ],
            &[TableMergeCells, TableUnmergeCells, TableStyleGallery],
            &[ToggleFormatDrawer, ToggleReviewDrawer],
            &[DeleteSlide],
        ],
        MenuTarget::Picture => &[
            CLIP,
            &[ReplacePicture, CropPicture],
            &[ToggleFormatDrawer, EditSizePos, ToggleReviewDrawer],
            &[DeleteSlide],
        ],
        MenuTarget::Chart => &[
            CLIP,
            &[EditChartData],
            &[ToggleFormatDrawer, EditSizePos, ToggleReviewDrawer],
            &[DeleteSlide],
        ],
    }
}

/// Whether a context menu command may run. Read-only decks keep only the
/// commands that copy, select or open a pane.
pub fn menu_enabled(read_only: bool, id: ActionId) -> bool {
    use ActionId::*;
    !read_only
        || matches!(
            id,
            Copy | SelectAll | ToggleReviewDrawer | ToggleFormatDrawer | PlayFromCurrent
        )
}

fn menu_label(id: ActionId, target: MenuTarget, read_only: bool, ko: bool) -> &'static str {
    use ActionId::*;
    match (id, target) {
        (ToggleReviewDrawer, _) if !read_only => {
            if ko {
                "새 댓글"
            } else {
                "New comment"
            }
        }
        (DeleteSlide, MenuTarget::Slide) => {
            if ko {
                "슬라이드 삭제"
            } else {
                "Delete slide"
            }
        }
        (ToggleFormatDrawer, _) => {
            if ko {
                "서식…"
            } else {
                "Format…"
            }
        }
        _ => id.label(ko),
    }
}

/// Theme accents in picker order. Index 2 is the orange accent.
const THEME_COLORS: [u32; 10] = [
    0x202124, 0xffffff, 0xd24726, 0xc00000, 0xffc000, 0x70ad47, 0x008575, 0x4472c4, 0x203864,
    0x7030a0,
];
const STANDARD_COLORS: [u32; 10] = [
    0xc00000, 0xff0000, 0xffc000, 0xffff00, 0x92d050, 0x00b050, 0x00b0f0, 0x0070c0, 0x002060,
    0x7030a0,
];
/// Lighter 80, 60 and 40%, then darker 25 and 50%.
const SHADES: [f32; 5] = [0.8, 0.6, 0.4, -0.25, -0.5];

fn shade(rgb: [u8; 3], f: f32) -> [u8; 3] {
    rgb.map(|c| {
        let c = f32::from(c);
        (if f > 0. {
            c + (255. - c) * f
        } else {
            c * (1. + f)
        })
        .round() as u8
    })
}

/// Color picker rows: theme, five tint and shade rows, standard, then up to
/// ten recent colors when there are any.
pub fn color_rows(recent: &[[u8; 3]]) -> Vec<Vec<[u8; 3]>> {
    let rgb = |v: u32| {
        let [_, r, g, b] = v.to_be_bytes();
        [r, g, b]
    };
    let theme = THEME_COLORS.map(rgb);
    let mut rows = vec![theme.to_vec()];
    rows.extend(SHADES.map(|f| theme.map(|c| shade(c, f)).to_vec()));
    rows.push(STANDARD_COLORS.map(rgb).to_vec());
    if !recent.is_empty() {
        rows.push(recent.iter().take(10).copied().collect());
    }
    rows
}

fn place(area: Rect, (x, y): (u16, u16), w: u16, h: u16) -> Rect {
    let (w, h) = (w.min(area.width), h.min(area.height));
    Rect::new(
        x.clamp(area.x, area.right() - w),
        y.clamp(area.y, area.bottom() - h),
        w,
        h,
    )
}

fn highlighted(bar: &Chrome<'_, '_>, view: &StudioFrameView<'_>, i: usize, hit: StudioHit) -> bool {
    view.ui.popover_selected == i || bar.hover == Some(hit)
}

fn color_picker(
    bar: &mut Chrome<'_, '_>,
    view: &StudioFrameView<'_>,
    at: (u16, u16),
    items: &[Choice],
    target: super::ColorTarget,
) {
    let p = view.palette;
    let ko = view.ui.ko;
    let swatches = color_rows(&view.ui.recent_colors);
    let recent = swatches.len() > 7;
    let height = 2 + 1 + 6 + 2 + if recent { 2 } else { 0 } + 2;
    let card = place(bar.area, at, 10 * 3 + 2, height);
    bar.card(card, false);
    let mut body = card.inner(Margin::new(1, 1));
    let headers = [
        (0, "Theme colors", "테마 색"),
        (6, "Standard colors", "표준 색"),
        (7, "Recent colors", "최근 색"),
    ];
    let mut index = 0;
    for (row_index, row) in swatches.iter().enumerate() {
        if let Some((_, en, k)) = headers.iter().find(|(at, ..)| *at == row_index) {
            let r = rows(&mut body, 1);
            bar.label(r, if ko { k } else { en }, p.ink_soft, Secondary);
        }
        let mut line = rows(&mut body, 1);
        for &rgb in row {
            let r = columns(&mut line, 3);
            if !r.is_empty() {
                let hit = StudioHit::PopoverItem(index);
                bar.register(r, hit);
                let on = highlighted(bar, view, index, hit);
                let [x, y, w, h] = bar.px(r);
                let rect = [x + 2., y + 2., w - 4., h - 4.];
                let [red, green, blue] = rgb;
                bar.ctx.surf.fill_rect(rect, [red, green, blue, 255]);
                let (width, edge) = if on {
                    (2., p.accent)
                } else {
                    (1., p.border_strong)
                };
                bar.ctx.surf.stroke_rounded_rect(rect, 1., width, edge);
            }
            index += 1;
        }
    }
    debug_assert_eq!(index + 1, items.len());
    let none = rows(&mut body, 1);
    if !none.is_empty() {
        let hit = StudioHit::PopoverItem(index);
        bar.register(none, hit);
        if highlighted(bar, view, index, hit) {
            bar.pill(none, p.accent_soft_hover);
        }
        let label = match (target, ko) {
            (super::ColorTarget::Text, true) => "자동",
            (super::ColorTarget::Text, false) => "Automatic",
            (_, true) => "없음",
            _ => "No color",
        };
        bar.center(none, label, p.ink, Secondary);
    }
    let hint = if ko {
        "사용자 지정 색: 서식 창 #RRGGBB"
    } else {
        "Custom color: #RRGGBB in Format pane"
    };
    bar.label(rows(&mut body, 1), hint, p.subtle, Secondary);
}

fn table_grid(
    bar: &mut Chrome<'_, '_>,
    view: &StudioFrameView<'_>,
    at: (u16, u16),
    (hr, hc): (usize, usize),
) {
    let p = view.palette;
    let card = place(bar.area, at, 8 * 3 + 2, 6 + 1 + 2);
    bar.card(card, false);
    let mut body = card.inner(Margin::new(1, 1));
    for r in 0..6 {
        let mut line = rows(&mut body, 1);
        for c in 0..8 {
            let cell = columns(&mut line, 3);
            if cell.is_empty() {
                continue;
            }
            bar.register(cell, StudioHit::TableGridCell(r, c));
            let on = r <= hr && c <= hc;
            let [x, y, w, h] = bar.px(cell);
            let rect = [x + 2., y + 2., w - 4., h - 4.];
            bar.ctx
                .surf
                .fill_rect(rect, if on { p.accent_soft } else { p.chrome_bg });
            bar.ctx.surf.stroke_rounded_rect(
                rect,
                1.,
                1.,
                if on { p.accent } else { p.border_strong },
            );
        }
    }
    let label = format!(
        "{} × {} {}",
        hc + 1,
        hr + 1,
        if view.ui.ko { "표" } else { "table" }
    );
    bar.center(rows(&mut body, 1), &label, p.ink, Secondary);
}

/// Light, medium and dark previews. Styles apply from the Table Design tab.
fn table_styles(bar: &mut Chrome<'_, '_>, view: &StudioFrameView<'_>, at: (u16, u16)) {
    let p = view.palette;
    let ko = view.ui.ko;
    let card = place(bar.area, at, 7 * 4 + 2, 3 * 3 + 1 + 2);
    bar.card(card, false);
    let mut body = card.inner(Margin::new(1, 1));
    for (en, k, tint) in [
        ("Light", "밝게", 0.85),
        ("Medium", "보통", 0.45),
        ("Dark", "어둡게", -0.25),
    ] {
        bar.label(
            rows(&mut body, 1),
            if ko { k } else { en },
            p.ink_soft,
            Secondary,
        );
        let mut line = rows(&mut body, 2);
        for v in &THEME_COLORS[2..9] {
            let swatch = columns(&mut line, 4);
            if swatch.is_empty() {
                continue;
            }
            let [_, r, g, b] = v.to_be_bytes();
            let [x, y, w, h] = bar.px(swatch);
            let rect = [x + 3., y + 3., w - 6., h - 6.];
            let head = if tint < 0. {
                shade([r, g, b], tint)
            } else {
                [r, g, b]
            };
            let band = shade([r, g, b], tint.abs().max(0.3));
            let [hr, hg, hb] = head;
            let [br, bg, bb] = band;
            bar.ctx.surf.fill_rect(rect, [br, bg, bb, 255]);
            bar.ctx.surf.fill_rect(
                [rect[0], rect[1], rect[2], rect[3] * 0.3],
                [hr, hg, hb, 255],
            );
            bar.ctx
                .surf
                .stroke_rounded_rect(rect, 1., 1., p.border_strong);
        }
    }
    let hint = if ko {
        "표 디자인 탭에서 적용"
    } else {
        "Apply from the Table Design tab"
    };
    bar.label(rows(&mut body, 1), hint, p.subtle, Secondary);
}

/// Context menus and Paste Special: one command per row with its shortcut.
fn menu_list(
    bar: &mut Chrome<'_, '_>,
    view: &StudioFrameView<'_>,
    at: (u16, u16),
    items: &[Choice],
    menu: RibbonPopover,
) {
    let p = view.palette;
    let ko = view.ui.ko;
    let context = matches!(menu, RibbonPopover::ContextMenu { .. });
    // (item index, label, shortcut, enabled, divider above)
    let mut entries: Vec<(Option<usize>, &str, &str, bool, bool)> = vec![];
    if let Some(target) = context_target(view) {
        let mut index = 0;
        for (g, group) in context_groups(target).iter().enumerate() {
            for (i, &id) in group.iter().enumerate() {
                entries.push((
                    Some(index),
                    menu_label(id, target, view.read_only, ko),
                    actions::meta(id).shortcut,
                    menu_enabled(view.read_only, id),
                    g > 0 && i == 0,
                ));
                index += 1;
            }
        }
    } else {
        let keep = if ko {
            "원본 서식 유지"
        } else {
            "Keep source formatting"
        };
        entries.push((Some(0), keep, "Ctrl+V", !view.read_only, false));
        entries.push((
            None,
            if ko { "텍스트만" } else { "Plain text" },
            "",
            false,
            true,
        ));
        entries.push((None, if ko { "그림" } else { "Picture" }, "", false, false));
    }
    debug_assert_eq!(entries.iter().flat_map(|e| e.0).count(), items.len());
    let mut width = 20;
    for (_, label, shortcut, ..) in &entries {
        width = width.max(bar.width(label, Secondary) + bar.width(shortcut, Secondary) + 6);
    }
    let card = place(bar.area, at, width + 2, entries.len() as u16 + 2);
    bar.card(card, false);
    let mut body = card.inner(Margin::new(1, 1));
    for (item, label, shortcut, enabled, divider) in entries {
        let mut r = rows(&mut body, 1);
        if r.is_empty() {
            break;
        }
        if divider {
            let [x, y, w, _] = bar.px(r);
            bar.ctx.surf.fill_rect([x + 6., y, w - 12., 1.], p.hairline);
        }
        if let (Some(i), true) = (item, enabled) {
            let hit = if context {
                StudioHit::ContextMenuItem(i)
            } else {
                StudioHit::PopoverItem(i)
            };
            bar.register(r, hit);
            if highlighted(bar, view, i, hit) {
                bar.pill(r, p.accent_soft_hover);
            }
        }
        let ink = if enabled { p.ink } else { p.subtle };
        if !shortcut.is_empty() {
            let sw = bar.width(shortcut, Secondary) + 1;
            let keys = trailing(&mut r, sw);
            bar.label(keys, shortcut, p.subtle, Secondary);
        }
        bar.label(r.inner(Margin::new(1, 0)), label, ink, Secondary);
    }
}

/// Search field over a scrolling list. Each name is drawn in its own face.
fn font_picker(
    bar: &mut Chrome<'_, '_>,
    view: &StudioFrameView<'_>,
    at: (u16, u16),
    items: &[Choice],
) {
    let p = view.palette;
    let ko = view.ui.ko;
    let visible = bar.area.height.saturating_sub(5).clamp(1, 12);
    let card = place(bar.area, at, 34, visible + 3);
    bar.card(card, false);
    let mut body = card.inner(Margin::new(1, 1));
    let search = rows(&mut body, 1);
    bar.register(search, StudioHit::PopoverSearchInput);
    let rect = bar.px(search);
    bar.ctx.surf.fill_rounded_rect(rect, 5., p.chrome_bg);
    bar.ctx
        .surf
        .stroke_rounded_rect(rect, 5., 1., p.border_strong);
    let filter = view.ui.font_filter.as_str();
    let (text, ink) = match (filter.is_empty(), ko) {
        (false, _) => (filter, p.ink),
        (true, true) => ("글꼴 검색", p.subtle),
        (true, false) => ("Search fonts", p.subtle),
    };
    bar.label(search.inner(Margin::new(1, 0)), text, ink, Secondary);
    if items.is_empty() {
        let none = if ko {
            "일치하는 글꼴 없음"
        } else {
            "No matching fonts"
        };
        bar.center(rows(&mut body, 1), none, p.subtle, Secondary);
        return;
    }
    let offset = selection_offset(
        view.ui.popover_selected,
        items.len(),
        usize::from(body.height),
        0,
    );
    let size = bar.size(Secondary);
    for (i, item) in items.iter().enumerate().skip(offset) {
        if body.is_empty() {
            break;
        }
        let r = rows(&mut body, 1);
        let hit = StudioHit::PopoverItem(i);
        bar.register(r, hit);
        if highlighted(bar, view, i, hit) {
            bar.pill(r, p.accent_soft_hover);
        }
        if let Choice::Font(name) = item {
            let rect = bar.px(r.inner(Margin::new(1, 0)));
            bar.ctx.draw_text(
                name,
                rect,
                size,
                p.ink,
                Attrs::new().family(Family::Name(name)),
            );
        }
    }
}

/// One row of shape tiles under category headers.
fn shape_gallery(
    bar: &mut Chrome<'_, '_>,
    view: &StudioFrameView<'_>,
    at: (u16, u16),
    items: &[Choice],
) {
    let p = view.palette;
    let ko = view.ui.ko;
    let cols = popover_columns(RibbonPopover::ShapeGallery);
    let tile = 6;
    let tile_rows = items.len().div_ceil(cols) as u16;
    let card = place(
        bar.area,
        at,
        cols as u16 * tile + 2,
        1 + tile_rows * 2 + 1 + 2,
    );
    bar.card(card, false);
    let mut body = card.inner(Margin::new(1, 1));
    let mut header = rows(&mut body, 1);
    for (span, en, k) in [
        (3, "Basic shapes", "기본 도형"),
        (2, "Lines", "선"),
        (1, "Text", "텍스트"),
    ] {
        let r = columns(&mut header, span * tile);
        bar.label(r, if ko { k } else { en }, p.ink_soft, Secondary);
    }
    for (row_index, chunk) in items.chunks(cols).enumerate() {
        let mut line = rows(&mut body, 2);
        for (c, item) in chunk.iter().enumerate() {
            let i = row_index * cols + c;
            let r = columns(&mut line, tile);
            if r.is_empty() {
                continue;
            }
            let hit = StudioHit::PopoverItem(i);
            bar.register(r, hit);
            let on = highlighted(bar, view, i, hit);
            let [x, y, w, h] = bar.px(r);
            let rect = [x + 3., y + 3., w - 6., h - 6.];
            bar.ctx.surf.fill_rounded_rect(
                rect,
                6.,
                if on { p.accent_soft_hover } else { p.chrome_bg },
            );
            bar.ctx
                .surf
                .stroke_rounded_rect(rect, 6., 1., if on { p.accent } else { p.border });
            if let Choice::Action(id) = item {
                let s = (w.min(h) * 0.6).max(12.);
                paint_action_icon(
                    bar.ctx.surf,
                    [x + (w - s) / 2., y + (h - s) / 2., s, s],
                    *id,
                    p.accent,
                );
            }
        }
    }
    let focus = match bar.hover {
        Some(StudioHit::PopoverItem(i)) => i,
        _ => view.ui.popover_selected,
    };
    if let Some(Choice::Action(id)) = items.get(focus) {
        bar.label(
            rows(&mut body, 1).inner(Margin::new(1, 0)),
            id.label(ko),
            p.ink,
            Secondary,
        );
    }
}

/// Type into the font picker's search field. True when the key edited it.
pub fn handle_popover_search_key(app: &mut StudioApp, k: KeyEvent) -> bool {
    if app.ui.active_popover != Some(RibbonPopover::FontPicker)
        || k.modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        return false;
    }
    let mut filter = std::mem::take(&mut app.ui.font_filter);
    app.editor.caret = filter.floor_char_boundary(app.editor.caret.min(filter.len()));
    let edited = app.editor.edit(&mut filter, k, true);
    app.ui.font_filter = filter;
    if edited {
        app.ui.popover_selected = 0;
    }
    edited
}

fn read_only_error(ko: bool) -> &'static str {
    if ko {
        "읽기 전용(--read-only)에서는 바꿀 수 없습니다"
    } else {
        "writes disabled by --read-only"
    }
}

/// The find bar: query, counter, match options, navigation and close on the
/// first row; the replacement and its two commands on the second.
/// Returns the caret cell of the focused field.
pub fn paint_find_bar(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) -> Option<(u16, u16)> {
    use StudioHit::*;
    let area = view.layout.find_bar;
    if area.is_empty() {
        return None;
    }
    let p = view.palette;
    let ko = view.ui.ko;
    let find = &view.ui.find;
    ctx.surf.clear(p.chrome_bar);
    let mut bar = Chrome::new(view, area, ctx, hits);
    let [_, _, w, h] = bar.px(area);
    bar.ctx.surf.fill_rect([0., h - 1., w, 1.], p.hairline);
    let labels = [
        ActionId::FindText.label(ko),
        ActionId::ReplaceText.label(ko),
    ];
    let lead_w = labels
        .map(|l| bar.width(l, Secondary))
        .into_iter()
        .max()
        .unwrap_or(0)
        + 2;
    let mut body = area;
    let mut row = rows(&mut body, 1);
    let lead = columns(&mut row, lead_w);
    bar.label(
        lead.inner(Margin::new(1, 0)),
        labels[0],
        p.ink_soft,
        Secondary,
    );
    for (label, hit, active) in [
        ("×", FindClose, false),
        ("▼", FindNext, false),
        ("▲", FindPrev, false),
        ("\\b", FindToggleWord, find.whole_word),
        ("Aa", FindToggleCase, find.case_sensitive),
    ] {
        if row.width > 16 {
            bar.button(trailing(&mut row, 4), hit, label, active);
        }
    }
    let n = find.matches.len();
    let counter = if n == 0 {
        "0/0".to_owned()
    } else {
        format!("{}/{n}", find.current + 1)
    };
    let width = bar.width(&counter, Secondary) + 2;
    let ink = if n == 0 && !find.query.is_empty() {
        p.badge_amber
    } else {
        p.ink_soft
    };
    bar.center(trailing(&mut row, width), &counter, ink, Secondary);
    let field_w = row.width;
    let focused = find.focused && !find.focus_replace;
    let mut cursor = find_field(&mut bar, view, row, FindInput, &find.query, focused);
    if find.replace_open {
        let mut row = rows(&mut body, 1);
        let lead = columns(&mut row, lead_w);
        bar.label(
            lead.inner(Margin::new(1, 0)),
            labels[1],
            p.ink_soft,
            Secondary,
        );
        let enabled = !view.read_only && n > 0;
        let one = if ko { "바꾸기" } else { "Replace" };
        let all = format!("{} ({n})", if ko { "모두" } else { "All" });
        let mut buttons = Rect {
            width: row.width.saturating_sub(field_w),
            x: row.x + field_w.min(row.width),
            ..row
        };
        for (label, hit) in [(one, FindReplaceOne), (all.as_str(), FindReplaceAll)] {
            let r = columns(&mut buttons, bar.width(label, Secondary) + 3);
            if enabled {
                bar.button(r, hit, label, false);
            } else {
                bar.center(r, label, p.subtle, Secondary);
            }
        }
        let field = Rect {
            width: field_w.min(row.width),
            ..row
        };
        let focused = find.focused && find.focus_replace;
        cursor = find_field(&mut bar, view, field, ReplaceInput, &find.replace, focused).or(cursor);
    }
    cursor
}

fn find_field(
    bar: &mut Chrome<'_, '_>,
    view: &StudioFrameView<'_>,
    r: Rect,
    hit: StudioHit,
    value: &str,
    focused: bool,
) -> Option<(u16, u16)> {
    if r.width < 3 {
        return None;
    }
    let p = view.palette;
    bar.register(r, hit);
    let [x, y, w, h] = bar.px(r);
    let rect = [x + 1., y + 2., w - 2., h - 4.];
    bar.ctx.surf.fill_rounded_rect(rect, 4., p.chrome_bg);
    let edge = if focused { p.accent } else { p.border_strong };
    bar.ctx.surf.stroke_rounded_rect(rect, 4., 1., edge);
    let caret = if focused {
        view.editor.caret.min(value.len())
    } else {
        value.len()
    };
    let at = bar.input(view, r.inner(Margin::new(1, 0)), value, caret);
    if focused {
        at
    } else {
        None
    }
}

/// Keys, paste and clicks for the open find bar. \`None\` passes the event on.
pub fn handle_find_event(app: &mut StudioApp, ev: &Event) -> Option<InputOutcome> {
    if !app.ui.find.open {
        return None;
    }
    match ev {
        Event::Key(k) if app.ui.find.focused => find_key(app, *k),
        Event::Paste(text) if app.ui.find.focused => {
            let find = &mut app.ui.find;
            let query = !find.focus_replace;
            let field = if query {
                &mut find.query
            } else {
                &mut find.replace
            };
            app.editor.paste(field, text, false);
            if query {
                app.find_refresh();
            }
            Some(InputOutcome::Base)
        }
        Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
            let hit = app.hits.hit(m.column, m.row)?;
            find_click(app, hit)
        }
        _ => None,
    }
}

fn report(app: &mut StudioApp, result: Result<impl Sized>) {
    if let Err(e) = result {
        app.toasts.error(e.to_string());
    }
}

fn focus_find_field(app: &mut StudioApp, replace: bool) {
    app.editor.flush();
    let find = &mut app.ui.find;
    find.focused = true;
    find.focus_replace = replace && find.replace_open;
    app.editor.caret = if find.focus_replace {
        find.replace.len()
    } else {
        find.query.len()
    };
}

fn find_click(app: &mut StudioApp, hit: StudioHit) -> Option<InputOutcome> {
    use StudioHit::*;
    match hit {
        FindInput | ReplaceInput => focus_find_field(app, hit == ReplaceInput),
        FindPrev | FindNext => {
            app.editor.flush();
            app.find_step(if hit == FindPrev { -1 } else { 1 });
        }
        FindReplaceOne => {
            let result = find_replace_current(app);
            report(app, result);
        }
        FindReplaceAll => {
            let result = app.find_replace_all();
            report(app, result);
        }
        FindToggleCase | FindToggleWord => {
            let find = &mut app.ui.find;
            if hit == FindToggleCase {
                find.case_sensitive = !find.case_sensitive;
            } else {
                find.whole_word = !find.whole_word;
            }
            app.find_refresh();
        }
        FindClose => {
            app.editor.flush();
            app.ui.find.open = false;
            app.ui.find.focused = false;
            return Some(InputOutcome::Base);
        }
        _ => return None,
    }
    app.ui.find.focused = true;
    Some(InputOutcome::Base)
}

fn find_key(app: &mut StudioApp, k: KeyEvent) -> Option<InputOutcome> {
    use KeyCode::*;
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let shift = k.modifiers.contains(KeyModifiers::SHIFT);
    let alt = k.modifiers.contains(KeyModifiers::ALT);
    match k.code {
        Esc => {
            app.editor.flush();
            app.ui.find.open = false;
            app.ui.find.focused = false;
        }
        Enter if ctrl && app.ui.find.replace_open => {
            app.editor.flush();
            let result = app.find_replace_all();
            report(app, result);
        }
        Enter if app.ui.find.focus_replace => {
            app.editor.flush();
            let result = find_replace_current(app);
            report(app, result);
        }
        Enter | F(3) => {
            app.editor.flush();
            app.find_step(if shift { -1 } else { 1 });
        }
        Tab | BackTab | Up | Down => {
            let replace = !app.ui.find.focus_replace;
            focus_find_field(app, replace);
        }
        Char('h' | 'H') if ctrl => {
            app.ui.find.replace_open = true;
            focus_find_field(app, true);
        }
        Char('f' | 'F') if ctrl => focus_find_field(app, false),
        Char('c' | 'C') if alt => {
            app.ui.find.case_sensitive = !app.ui.find.case_sensitive;
            app.find_refresh();
        }
        Char('w' | 'W') if alt => {
            app.ui.find.whole_word = !app.ui.find.whole_word;
            app.find_refresh();
        }
        _ if ctrl || alt => return None,
        _ => {
            let find = &mut app.ui.find;
            let query = !find.focus_replace;
            let field = if query {
                &mut find.query
            } else {
                &mut find.replace
            };
            if !app.editor.edit(field, k, true) {
                return None;
            }
            if query {
                app.find_refresh();
            }
        }
    }
    Some(InputOutcome::Base)
}

/// Replace only the current match as one undoable edit, then show the next
/// match. \`Ok(false)\` when there is nothing to replace.
pub fn find_replace_current(app: &mut StudioApp) -> Result<bool> {
    ensure!(!app.read_only, "{}", read_only_error(app.ui.ko));
    app.editor.flush();
    let current = app.ui.find.current;
    let Some(m) = app.ui.find.matches.get(current).cloned() else {
        return Ok(false);
    };
    let find = &app.ui.find;
    let with = find.replace.clone();
    let expected = |text: &str| {
        let found = text.get(m.start_byte..m.end_byte);
        found.is_some_and(|s| {
            if find.case_sensitive {
                s == find.query
            } else {
                s.eq_ignore_ascii_case(&find.query)
            }
        })
    };
    let stale = if app.ui.ko {
        "찾은 위치가 바뀌었습니다. 다시 찾으세요"
    } else {
        "The match changed; search again"
    };
    let deck = app.session.deck();
    let edit = match (m.source_kind.as_str(), m.shape_id) {
        ("shape", Some(shape_id)) => {
            let node = super::selected_shape(deck.shapes(m.slide_id)?, shape_id).context(stale)?;
            let ShapeKind::Shape {
                text: Some(body), ..
            } = node.kind
            else {
                anyhow::bail!(stale);
            };
            ensure!(expected(&crate::audit::plain(&body)), stale);
            PptxEdit::SetText {
                slide_id: m.slide_id,
                shape_id,
                text: replace_span(&body, m.start_byte, m.end_byte, &with).context(stale)?,
            }
        }
        ("notes", _) => {
            let notes = deck.notes(m.slide_id)?.context(stale)?;
            ensure!(expected(&crate::audit::plain(&notes.body)), stale);
            PptxEdit::SetNotes {
                slide_id: m.slide_id,
                body: replace_span(&notes.body, m.start_byte, m.end_byte, &with).context(stale)?,
            }
        }
        _ => anyhow::bail!(stale),
    };
    let label = ActionId::ReplaceText.label(app.ui.ko);
    if !app.apply_labeled_edits(&[edit], Some(label), None)? {
        return Ok(false);
    }
    app.find_refresh();
    // Matches inside the inserted text are skipped, so "a" → "aa" still advances.
    let end = m.start_byte + with.len();
    let same = |n: &FindMatch| {
        (n.slide_id, n.shape_id, &n.source_kind) == (m.slide_id, m.shape_id, &m.source_kind)
    };
    let inside = app
        .ui
        .find
        .matches
        .iter()
        .filter(|n| same(n) && n.start_byte >= m.start_byte && n.start_byte < end)
        .count();
    let next = current + inside;
    app.ui.find.current = if next < app.ui.find.matches.len() {
        next
    } else {
        0
    };
    app.find_step(0);
    Ok(true)
}

/// Replace a byte span of the plain text, where paragraphs are joined by a
/// newline. The first run in the span takes the new text and keeps its style.
/// \`None\` when the span crosses a paragraph break or splits a character.
pub fn replace_span(body: &TextBody, start: usize, end: usize, with: &str) -> Option<TextBody> {
    let mut body = body.clone();
    let mut offset = 0;
    let mut placed = false;
    for (pi, para) in body.paragraphs.iter_mut().enumerate() {
        offset += usize::from(pi > 0);
        let para_start = offset;
        for run in &mut para.runs {
            let (a, b) = (offset, offset + run.text.len());
            offset = b;
            if a < end && b > start {
                let (from, to) = (start.max(a) - a, end.min(b) - a);
                if !run.text.is_char_boundary(from) || !run.text.is_char_boundary(to) {
                    return None;
                }
                run.text
                    .replace_range(from..to, if placed { "" } else { with });
                placed = true;
            }
        }
        if (para_start..=offset).contains(&start) && end > offset {
            return None;
        }
    }
    placed.then_some(body)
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
                Menu::ThemeGallery => assert_eq!(choices.len(), 5),
                Menu::ShapeGallery => assert_eq!(choices.len(), 6),
                // Theme, five tint and shade rows, standard, then None.
                Menu::ColorPicker(_) => assert_eq!(choices.len(), 71),
                Menu::ArrangeMenu => assert_eq!(choices.len(), 12),
                Menu::ContextMenu { x: 5, y: 9, .. } => assert_eq!((card.x, card.y), (5, 9)),
                Menu::FontPicker => assert!(choices.len() >= 7),
                Menu::FontSizePicker => assert_eq!(choices.len(), 13),
                _ => assert!(!choices.is_empty()),
            }
            let context = matches!(menu, Menu::ContextMenu { .. });
            // The font list scrolls, so only its first rows are painted.
            let painted = if menu == Menu::FontPicker {
                7
            } else {
                choices.len()
            };
            for i in 0..painted {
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
