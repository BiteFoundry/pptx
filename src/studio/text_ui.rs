//! Cell projection of the shared Studio state. All hits use terminal coordinates.
use super::{actions, ActionId, EditMode, RibbonTabId, StudioFrameView, StudioHit};
use super::{
    chrome::{columns, rows, trailing},
    geom::{DrawTool, ResizeHandle},
    DrawerKind, RibbonPopover, ViewMode,
};
use crate::{
    audit::plain,
    render::{SceneOp, SlideScene},
};
use bitefoundry_pptx::{
    BulletSpec, ColorSpec, FillSpec, GraphicFrameKind, Inheritance, PlaceholderRef, ShapeKind,
    ShapeNode, TableData, TextStyle, Transform2D,
};
use bitefoundry_runtime::{sanitize_terminal_inline as inline, sanitize_terminal_text};
use bitefoundry_tui_chrome::{
    apply_backdrop_scrim, centered_modal_rect, draw_elevated_card, fill_surface,
    render_confirm_modal_with_layout, render_palette_modal, selection_offset, truncate_width,
    wrap_plain_text, Editor, FrameStyles, ToastLevel,
};
use bitefoundry_tui_mouse::HitMap;
use ratatui::{
    buffer::Buffer,
    layout::{Margin, Rect},
    style::{Color, Modifier, Style},
    symbols::border,
    widgets::{Block, Paragraph, Widget, Wrap},
    Frame,
};
use std::borrow::Cow;
use unicode_width::UnicodeWidthStr;
use StudioHit::*;

type Hits = HitMap<StudioHit>;

pub(super) fn paint_row(buf: &mut Buffer, row: Rect, label: &str, style: Style) {
    if row.is_empty() {
        return;
    }
    buf.set_style(row, style);
    buf.set_stringn(row.x, row.y, label, row.width as usize, style);
}

// Divide a short row among all controls, giving spare cells back to longer labels.
pub(super) fn buttons(
    buf: &mut Buffer,
    hits: &mut Hits,
    row: Rect,
    items: &[(&str, Style, StudioHit)],
) {
    if row.is_empty() {
        return;
    }
    let mut x = row.x;
    let mut cap = items.iter().map(|(s, ..)| s.width() + 2).max().unwrap_or(0);
    while items
        .iter()
        .map(|(s, ..)| (s.width() + 2).min(cap))
        .sum::<usize>()
        > row.width as usize
    {
        cap -= 1;
    }
    for &(label, style, hit) in items {
        let w = (label.width() + 2).min(cap) as u16;
        if w == 0 {
            break;
        }
        let rect = Rect::new(x, row.y, w, 1);
        let pad = u16::from(w > 2);
        let label = truncate_width(label, (w - pad) as usize);
        buf.set_style(rect, style);
        buf.set_stringn(x + pad, row.y, label, (w - pad) as usize, style);
        hits.push(rect, hit);
        x += w;
    }
}

fn top(buf: &mut Buffer, view: &StudioFrameView<'_>, hits: &mut Hits) {
    let s = &view.styles;
    let ko = view.ui.ko;
    let area = view.layout.top;
    buf.set_style(area, s.header_style());
    let Some(row) = area.rows().next() else {
        return;
    };
    let mut quick = row;
    let play = if ko { "F5 재생" } else { "F5 Play" };
    // Undo and Redo name what they would change when the row has room.
    let history = |id: ActionId, can: bool, what: Option<&str>| {
        let style = if can {
            s.primary_style()
        } else {
            s.muted_style()
        };
        let label = match what.filter(|_| can && row.width >= 110) {
            Some(what) => format!("{} · {}", id.label(ko), truncate_width(&inline(what), 16)),
            None => id.label(ko).into(),
        };
        (label, style)
    };
    let (undo, undo_style) = history(ActionId::Undo, view.can_undo, view.undo_label);
    let (redo, redo_style) = history(ActionId::Redo, view.can_redo, view.redo_label);
    let controls = [
        (undo.as_str(), undo_style, Action(ActionId::Undo)),
        (redo.as_str(), redo_style, Action(ActionId::Redo)),
        (
            ActionId::Save.label(ko),
            s.primary_style(),
            Action(ActionId::Save),
        ),
        (
            play,
            s.brand_pill_style(false),
            Action(ActionId::PlayFromStart),
        ),
    ];
    let reserve = controls.iter().map(|a| a.0.width() + 2).sum::<usize>();
    quick.width = (reserve as u16).min(row.width.saturating_sub(12));
    quick.x = row.right() - quick.width;
    let mut left = Rect::new(row.x, row.y, row.width - quick.width, 1);
    for (on, en, ko_label, style, hit) in [
        (
            view.external_changed,
            "CHANGED · F10",
            "외부 변경 · F10",
            s.warn_pill_style(),
            Some(StatusBadgeReload),
        ),
        (
            view.has_macros,
            "MACROS",
            "매크로",
            s.warn_pill_style(),
            None,
        ),
        (
            view.is_protected,
            "PROTECTED",
            "보호됨",
            s.tag_pill_style(),
            None,
        ),
        (view.is_signed, "SIGNED", "서명됨", s.tag_pill_style(), None),
        (
            view.read_only,
            "READ-ONLY",
            "읽기 전용",
            s.tag_pill_style(),
            None,
        ),
    ] {
        let label = format!(" {} ", if ko { ko_label } else { en });
        let w = label.width() as u16;
        if !on || left.width < w + 14 {
            continue;
        }
        let r = trailing(&mut left, w);
        paint_row(buf, r, &label, style);
        if let Some(hit) = hit {
            hits.push(r, hit);
        }
        trailing(&mut left, 1);
    }
    if view.dirty && left.width >= 3 {
        let r = trailing(&mut left, 3);
        buf.set_stringn(r.x, r.y, " * ", 3, s.warn_pill_style());
    }
    let title = format!(" PPTX  {}", view.deck_title);
    buf.set_stringn(
        left.x,
        left.y,
        truncate_width(&title, left.width as usize),
        left.width as usize,
        s.title(true),
    );
    buttons(buf, hits, quick, &controls);
    let mut ribbon = area.rows().skip(view.layout.title_rows as usize);
    let Some(tabs) = ribbon.next() else { return };
    let tab_items: Vec<_> = RibbonTabId::visible(view.ui.focus_context)
        .map(|tab| {
            let tip = tab.keytip();
            let text = if view.ui.keytips_open {
                Cow::Owned(format!("[{tip}]{}", tab.label(ko)))
            } else {
                Cow::Borrowed(tab.label(ko))
            };
            let prefixed = view
                .ui
                .keytip_prefix
                .is_some_and(|ch| view.ui.keytips_open && tip.starts_with(ch));
            let style = if prefixed {
                s.brand_pill_style(false)
            } else if tab == view.ui.active_tab {
                s.nav_selection()
            } else if tab.is_contextual() {
                s.accent_bold_style()
            } else {
                s.secondary_style()
            };
            (text, style, RibbonTab(tab))
        })
        .collect();
    let tabs_data: Vec<_> = tab_items
        .iter()
        .map(|(text, style, hit)| (text.as_ref(), *style, *hit))
        .collect();
    buttons(buf, hits, tabs, &tabs_data);
    if let Some(mut row) = ribbon.next() {
        buf.set_style(row, s.surface_bar_style());
        let mut overflow = false;
        let mut items = actions::ribbon_groups(view.ui.active_tab)
            .iter()
            .flat_map(|g| g.actions.iter().enumerate())
            .peekable();
        while let Some((index, &id)) = items.next() {
            let separator = index == 0 && row.x != area.x;
            let label = id.label(ko);
            let w = label.width() as u16 + 2;
            if w + u16::from(separator) + if items.peek().is_some() { 4 } else { 0 } > row.width {
                overflow = true;
                break;
            }
            if separator {
                paint_row(buf, columns(&mut row, 1), "│", s.muted_style())
            }
            buttons(
                buf,
                hits,
                columns(&mut row, w),
                &[(label, ribbon_style(view, id), Action(id))],
            );
        }
        if overflow {
            let w = row.width.min(4);
            paint_row(
                buf,
                Rect::new(row.right() - w, row.y, w, 1),
                " ⋯",
                s.brand_pill_style(false),
            );
            hits.push(Rect::new(row.right() - w, row.y, w, 1), RibbonOverflow);
        }
    }
}

/// Pressed toggles stand out; Undo and Redo dim when there is nothing to change.
fn ribbon_style(view: &StudioFrameView<'_>, id: ActionId) -> Style {
    use ActionId::*;
    let (s, ui) = (&view.styles, view.ui);
    let on = match id {
        ToggleBold => view.bold_state.is_on(),
        ToggleItalic => view.italic_state.is_on(),
        ToggleUnderline => view.underline_state.is_on(),
        ToggleRulers => ui.show_rulers,
        ToggleGridlines => ui.show_gridlines,
        ToggleGuides => ui.show_guides,
        DrawPen => ui.draw_tool == DrawTool::Pen,
        DrawHighlighter => ui.draw_tool == DrawTool::Highlighter,
        DrawEraser => ui.draw_tool == DrawTool::Eraser,
        ViewNormal => ui.view_mode == ViewMode::Normal,
        ViewSlideSorter => ui.view_mode == ViewMode::SlideSorter,
        ViewSlideMaster => ui.view_mode == ViewMode::SlideMaster,
        ViewFocus => ui.view_mode == ViewMode::Focus,
        ToggleMouseCapture => ui.mouse_capture,
        Undo if !view.can_undo => return s.muted_style(),
        Redo if !view.can_redo => return s.muted_style(),
        _ => super::chrome::pane_active(view, id),
    };
    if on {
        s.nav_selection()
    } else {
        s.primary_style()
    }
}

fn untitled(title: Option<&str>, ko: bool) -> &str {
    title.filter(|t| !t.trim().is_empty()).unwrap_or(if ko {
        "(제목 없음)"
    } else {
        "(Untitled)"
    })
}

fn outline(buf: &mut Buffer, view: &StudioFrameView<'_>, hits: &mut Hits, area: Rect) {
    let s = &view.styles;
    let ko = view.ui.ko;
    buf.set_style(area, s.sidebar_style());
    let mut rows = area.rows();
    let Some(header) = rows.next() else { return };
    let master = view.ui.view_mode == ViewMode::SlideMaster;
    let label = match (view.ui.filmstrip_open, master, ko) {
        (false, ..) => " »",
        (true, true, true) => " « 마스터",
        (true, true, false) => " « Master",
        (true, false, true) => " « 슬라이드",
        (true, false, false) => " « Slides",
    };
    paint_row(buf, header, label, s.title(false));
    hits.push(header, FilmstripToggle);
    if !view.ui.filmstrip_open {
        return;
    }
    if view.ui.view_mode == ViewMode::SlideMaster {
        let parts = super::filmstrip::master_parts(view.deck)
            .into_iter()
            .enumerate();
        for (row, (i, entry)) in rows.zip(parts.skip(view.ui.master_scroll)) {
            let style = if view.ui.master_part.as_deref() == Some(entry.part.as_str()) {
                s.nav_selection()
            } else if entry.layout {
                s.primary_style()
            } else {
                s.accent_bold_style()
            };
            let name = if entry.layout {
                inline(layout_label(&entry.name, ko)).into_owned()
            } else {
                inline(&entry.name).into_owned()
            };
            let label = format!("{}{name}", if entry.layout { "   " } else { " " });
            paint_row(buf, row, &truncate_width(&label, row.width.into()), style);
            hits.push(row, MasterPart(i));
        }
        return;
    }
    let sections = view.deck.sections();
    let mut collapsed = false;
    for slide in view.deck.slides().iter().skip(view.ui.filmstrip_scroll) {
        if let Some((i, section)) = (sections.iter().enumerate())
            .find(|(_, sec)| sec.slide_ids.first() == Some(&slide.slide_id))
        {
            let Some(row) = rows.next() else { break };
            collapsed = view.ui.collapsed_sections.contains(&section.id);
            let arrow = if collapsed { "▸" } else { "▾" };
            let label = format!(" {arrow} {}", inline(&section.name));
            paint_row(
                buf,
                row,
                &truncate_width(&label, row.width.into()),
                s.accent_bold_style(),
            );
            hits.push(row, SectionHeader(i));
            hits.push(
                Rect {
                    width: row.width.min(3),
                    ..row
                },
                SectionToggle(i),
            );
        }
        if collapsed {
            continue;
        }
        let Some(row) = rows.next() else { break };
        let title = untitled(slide.title.as_deref(), ko);
        let hidden = if slide.hidden {
            if ko {
                "[숨김] "
            } else {
                "[H] "
            }
        } else {
            ""
        };
        let style = if slide.index == view.active_slide_index
            || view.ui.selected_slide_ids.contains(&slide.slide_id)
        {
            s.nav_selection()
        } else if slide.hidden {
            s.muted_style()
        } else {
            s.primary_style()
        };
        let label = format!(" {} {hidden}{}", slide.index + 1, inline(title));
        paint_row(buf, row, &truncate_width(&label, row.width as usize), style);
        hits.push(row, FilmstripSlide(slide.slide_id));
    }
}

/// Each cell a row shows, as its first column and the columns it spans.
fn spans(cells: &[bitefoundry_pptx::TableCell], cols: usize) -> Vec<(usize, usize)> {
    let mut out = vec![];
    let mut c = 0;
    while c < cols {
        let span = cells
            .get(c)
            .map_or(1, |cell| cell.grid_span.max(1) as usize);
        let span = span.min(cols - c);
        out.push((c, span));
        c += span;
    }
    out
}

fn table_preview(table: &TableData, width: usize, ko: bool) -> Vec<String> {
    let cols = table.cols_emu.len().min(width.saturating_sub(1) / 3);
    if cols == 0 {
        return vec![if ko { "표" } else { "Table" }.into()];
    }
    let cell = ((width - 1) / cols - 1).min(20);
    // A merged cell takes the borders between the columns it spans.
    let wide = |span: usize| cell * span + span - 1;
    let rule =
        |cells: Option<&[bitefoundry_pptx::TableCell]>, left: char, mid: char, right: char| {
            let parts: Vec<_> = spans(cells.unwrap_or_default(), cols)
                .iter()
                .map(|&(_, n)| "─".repeat(wide(n)))
                .collect();
            format!("{left}{}{right}", parts.join(&mid.to_string()))
        };
    let first = table.rows.first().map(|r| r.cells.as_slice());
    let mut lines = vec![rule(first, '┌', '┬', '┐')];
    for row in &table.rows {
        let mut line = String::from("│");
        for (c, n) in spans(&row.cells, cols) {
            // The first cell of a vertical merge holds the text.
            let value = (row.cells.get(c))
                .filter(|cell| !cell.v_merge && !cell.h_merge)
                .map(|cell| plain(&cell.text))
                .unwrap_or_default();
            let value = truncate_width(&inline(&value), wide(n));
            line.push_str(&value);
            line.push_str(&" ".repeat(wide(n) - value.width()));
            line.push('│');
        }
        lines.push(line);
    }
    let last = table.rows.last().map(|r| r.cells.as_slice());
    lines.push(rule(last, '└', '┴', '┘'));
    lines
}

pub(super) fn shape_rows(
    shapes: &[ShapeNode],
    width: usize,
    depth: usize,
    ko: bool,
    rows: &mut Vec<(u32, String)>,
) {
    let indent = "  ".repeat(depth);
    let available = width.saturating_sub(indent.len());
    for shape in shapes {
        let name = inline(&shape.name);
        let mut push = |text: String| rows.push((shape.id, format!("{indent}{text}")));
        match &shape.kind {
            ShapeKind::Shape {
                text: Some(body), ..
            } if !body.paragraphs.is_empty() => {
                let mut counters = [0u32; 9];
                for p in &body.paragraphs {
                    let level = usize::from(p.level).min(8);
                    counters[level + 1..].fill(0);
                    let bullet = match &p.style.bullet {
                        Some(BulletSpec::Char(c)) => format!("{} ", inline(c)),
                        Some(BulletSpec::AutoNum { start_at, .. }) => {
                            counters[level] = counters[level].saturating_add(1).max(*start_at);
                            format!("{}. ", counters[level])
                        }
                        _ => String::new(),
                    };
                    let text: String = p.runs.iter().map(|r| r.text.as_str()).collect();
                    let line = format!(
                        "{}{bullet}{}",
                        "  ".repeat(level),
                        sanitize_terminal_text(&text)
                    );
                    for line in wrap_plain_text(&line, available) {
                        push(line);
                    }
                }
            }
            ShapeKind::Shape { .. } => push(format!("◇ {name}")),
            ShapeKind::Picture {
                part_path,
                svg_part_path,
                ..
            } => {
                let path = if part_path.is_empty() {
                    svg_part_path.as_deref().unwrap_or(&name)
                } else {
                    part_path
                };
                let file = path.rsplit('/').next().unwrap_or(path);
                let alt = shape
                    .alt_desc
                    .as_deref()
                    .or(shape.alt_title.as_deref())
                    .unwrap_or("");
                push(format!(
                    "{} · {}  {}",
                    if ko { "그림" } else { "Picture" },
                    inline(file),
                    inline(alt)
                ));
            }
            ShapeKind::Connector { .. } => push(format!(
                "{} · {name}",
                if ko { "연결선" } else { "Connector" }
            )),
            ShapeKind::Ink { .. } => push(format!("{} · {name}", if ko { "잉크" } else { "Ink" })),
            ShapeKind::Group { children, .. } => {
                push(format!("{} · {name}", if ko { "그룹" } else { "Group" }));
                shape_rows(children, width, depth + 1, ko, rows);
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::Table(t)) => {
                for line in table_preview(t, available, ko) {
                    push(line);
                }
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::Chart(c)) => {
                let title = inline(c.title.as_deref().unwrap_or(&name));
                push(format!("{} · {title}", if ko { "차트" } else { "Chart" }));
                for series in &c.series {
                    let values = series
                        .values
                        .iter()
                        .map(|v| v.map_or_else(|| "–".into(), |n| n.to_string()))
                        .collect::<Vec<_>>()
                        .join("  ");
                    push(format!("{}  {values}", inline(&series.name)));
                }
            }
            ShapeKind::GraphicFrame(_) => {
                push(format!("{} · {name}", if ko { "개체" } else { "Object" }))
            }
        }
    }
}

fn slide_label(view: &StudioFrameView<'_>) -> String {
    let total = view.deck.slides().len();
    let n = (view.active_slide_index + 1).min(total);
    format!(
        "{} {n}/{total}",
        if view.ui.ko { "슬라이드" } else { "Slide" }
    )
}

pub(super) fn stage(area: Rect, w: f32, h: f32, cell: (u16, u16)) -> Rect {
    let ratio = w / h * f32::from(cell.1) / f32::from(cell.0);
    let width = area.width.min((area.height as f32 * ratio).round() as u16);
    let height = area.height.min((area.width as f32 / ratio).round() as u16);
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

/// Project a transform onto `inner`, a page `page_pt` points in size.
fn project(inner: Rect, page_pt: (f32, f32), t: Transform2D) -> Rect {
    let [x, y, w, h] = [t.off_x, t.off_y, t.ext_cx, t.ext_cy].map(|v| v as f32 / 12700.);
    let col = |n: f32| (inner.width as f32 * n / page_pt.0).round() as u16;
    let row = |n: f32| (inner.height as f32 * n / page_pt.1).round() as u16;
    Rect::new(
        inner.x.saturating_add(col(x)),
        inner.y.saturating_add(row(y)),
        col(w).max(1),
        row(h).max(1),
    )
    .intersection(inner)
}

const DASHED: border::Set = border::Set {
    horizontal_top: "╌",
    horizontal_bottom: "╌",
    vertical_left: "╎",
    vertical_right: "╎",
    ..border::PLAIN
};

/// Unused layout placeholder at `index` in the exact order `slide_card` registers `Placeholder(i)`.
pub(super) fn deck_placeholder_guide(
    deck: &bitefoundry_pptx::PptxDeck,
    slide_id: u32,
    index: usize,
) -> Option<crate::render::PlaceholderGuide> {
    let resolved = deck.slide_resolved(slide_id).ok()?;
    let inherit = &resolved.slide;
    let layout = deck
        .layouts()
        .iter()
        .find(|l| Some(&l.part_path) == inherit.layout_part.as_ref())?;
    let slot = layout
        .placeholders
        .iter()
        .filter(|s| {
            !inherit
                .placeholders
                .iter()
                .any(|p| p.layout.as_ref() == Some(&s.placeholder))
        })
        .filter_map(|s| Some((s, s.effective_xfrm.or(s.raw_xfrm)?)))
        .nth(index)?;
    let (s, t) = slot;
    Some(crate::render::PlaceholderGuide {
        kind: s.placeholder.kind.clone(),
        idx: s.placeholder.idx,
        rect_pt: [t.off_x, t.off_y, t.ext_cx, t.ext_cy].map(|v| v as f32 / 12700.),
    })
}

pub(super) fn slide_card(
    buf: &mut Buffer,
    view: &StudioFrameView<'_>,
    hits: &mut Hits,
    area: Rect,
    scene: Option<&SlideScene>,
) {
    let Some(slide) = view.deck.slides().get(view.active_slide_index) else {
        return;
    };
    let ko = view.ui.ko;
    let show = view.ui.slideshow.is_some();
    let size = &view.deck.summary().slide_size;
    let page = (size.cx_emu as f32 / 12700., size.cy_emu as f32 / 12700.);
    let card = stage(area, size.cx_emu as f32, size.cy_emu as f32, view.cell_px);
    if card.is_empty() {
        return;
    }
    let resolved = view.deck.slide_resolved(slide.slide_id).ok();
    let inherit = resolved.as_ref().map(|r| &r.slide);
    let rgb = |c: bitefoundry_pptx::RgbaColor| Color::Rgb(c.r, c.g, c.b);
    let bg = inherit
        .and_then(|i| i.background.as_ref()?.effective_color)
        .map(rgb)
        .filter(|c| *c != Color::Rgb(255, 255, 255))
        .unwrap_or(Color::Rgb(250, 249, 246));
    let paper = Style::default().bg(bg).fg(Color::Rgb(39, 45, 60));
    fill_surface(buf, card, paper);
    let mut border = Block::bordered().border_style(Style::default().fg(Color::Rgb(149, 155, 167)));
    if !show {
        let hidden = if !slide.hidden {
            ""
        } else if ko {
            " [숨김]"
        } else {
            " [H]"
        };
        border = border.title(format!(" {}{hidden} ", slide_label(view)));
    }
    border.render(card, buf);
    let inner = card.inner(Margin::new(1, 1));
    if inner.is_empty() {
        return;
    }
    // Unused layout placeholders, listed as `SlideScene::build` lists its guides.
    let layout = inherit.and_then(|i| {
        let mut layouts = view.deck.layouts().iter();
        Some((
            i,
            layouts.find(|l| Some(&l.part_path) == i.layout_part.as_ref())?,
        ))
    });
    let unused = layout.into_iter().flat_map(|(i, l)| {
        let used = |slot: &PlaceholderRef| {
            i.placeholders
                .iter()
                .any(|p| p.layout.as_ref() == Some(slot))
        };
        l.placeholders.iter().filter(move |s| !used(&s.placeholder))
    });
    let guides =
        unused.filter_map(|s| Some((&s.placeholder.kind, s.effective_xfrm.or(s.raw_xfrm)?)));
    if !show {
        for (i, (kind, t)) in guides.enumerate() {
            let label = match (ko, kind.as_str()) {
                (true, "title" | "ctrTitle") => "제목을 입력하십시오",
                (true, "subTitle") => "부제목을 입력하십시오",
                (false, "title" | "ctrTitle") => "Click to add title",
                (false, "subTitle") => "Click to add subtitle",
                (true, _) => "텍스트를 입력하십시오",
                _ => "Click to add text",
            };
            let rect = project(inner, page, t);
            if rect.is_empty() {
                continue;
            }
            let style = Style::default().fg(Color::Rgb(104, 112, 128));
            Block::bordered()
                .border_set(DASHED)
                .border_style(style)
                .render(rect, buf);
            let mid =
                Rect::new(rect.x, rect.y + rect.height / 2, rect.width, 1).inner(Margin::new(1, 0));
            fill_surface(buf, mid, paper);
            Paragraph::new(label)
                .centered()
                .style(style)
                .render(mid, buf);
            hits.push(rect, Placeholder(i));
        }
    }
    let fetched = view.active_shapes.map_or_else(
        || view.deck.shapes(slide.slide_id).map(Cow::Owned),
        |shapes| Ok(Cow::Borrowed(shapes)),
    );
    let shapes = match fetched {
        Ok(shapes) => shapes,
        Err(e) => {
            return paint_row(
                buf,
                inner,
                &inline(&e.to_string()),
                view.styles.error_style(),
            )
        }
    };
    let mut hidden = view.active_hidden_shapes.clone();
    if show {
        hidden.extend(super::slideshow::build_hidden(view));
    }
    let badges = !show
        && (view.ui.active_tab == RibbonTabId::Animations
            || view
                .right_drawer
                .is_some_and(|d| d.kind == DrawerKind::Animations));
    let primary = (view.ui.selected_shape_id).or(view.manip.selected_ids.first().copied());
    let mut handles = None;
    let mut flow = inner;
    for (index, shape) in shapes.iter().enumerate() {
        if hidden.contains(&shape.id) {
            continue;
        }
        let bounds = view
            .manip
            .previews
            .get(&shape.id)
            .copied()
            .or(shape.effective_xfrm)
            .or(shape.raw_xfrm);
        let mut rect = bounds.map_or(flow, |t| project(inner, page, t));
        if rect.is_empty() {
            continue;
        }
        let mut style = paper;
        if let (
            Some(inherit),
            ShapeKind::Shape {
                fill: FillSpec::Solid(c),
                ..
            },
        ) = (inherit, &shape.kind)
        {
            if let Some(color) = inherit.theme.resolve(c, &inherit.color_map, None) {
                style = style.bg(rgb(color))
            }
        }
        let look = match scene {
            Some(s) => s.ops.iter().rev().find_map(|op| match op {
                SceneOp::DrawText { shape_id, runs, .. } if *shape_id == shape.id => {
                    runs.first().map(|r| (r.color, r.bold, r.italic))
                }
                _ => None,
            }),
            None => inherit.and_then(|i| run_look(i, shape)),
        };
        if let Some(([r, g, b, _], bold, italic)) = look {
            style = style.fg(Color::Rgb(r, g, b));
            if italic {
                style = style.add_modifier(Modifier::ITALIC)
            }
            if bold {
                style = style.add_modifier(Modifier::BOLD)
            }
        }
        if shape
            .placeholder
            .as_ref()
            .is_some_and(|p| matches!(p.kind.as_str(), "title" | "ctrTitle"))
            || (show && index == 0 && slide.title.is_none())
        {
            style = style.add_modifier(Modifier::BOLD);
        }
        let mut lines = vec![];
        shape_rows(
            std::slice::from_ref(shape),
            rect.width.into(),
            0,
            ko,
            &mut lines,
        );
        let height = lines.len().max(1) as u16;
        if bounds.is_none() {
            rect = rows(&mut flow, height)
        } else if matches!(
            shape.kind,
            ShapeKind::GraphicFrame(_) | ShapeKind::Group { .. }
        ) {
            rect.height = rect.height.max(height).min(inner.bottom() - rect.y);
        }
        let selected = view.ui.selected_shape_id == Some(shape.id)
            || view.manip.selected_ids.contains(&shape.id);
        if !show && selected {
            style = view.styles.nav_selection().add_modifier(Modifier::BOLD)
        }
        if !show && primary == Some(shape.id) && rect.width >= 3 && rect.height >= 2 {
            handles = Some((shape.id, rect));
        }
        fill_surface(buf, rect, style);
        if !show {
            hits.push(rect, CanvasShape(shape.id));
            if let ShapeKind::GraphicFrame(GraphicFrameKind::Table(table)) = &shape.kind {
                let cols = table
                    .cols_emu
                    .len()
                    .min(rect.width.saturating_sub(1) as usize / 3);
                if cols > 0 {
                    let stride = ((rect.width - 1) / cols as u16).min(21);
                    for (r, row) in table
                        .rows
                        .iter()
                        .take(rect.height.saturating_sub(1) as usize)
                        .enumerate()
                    {
                        for (c, n) in spans(&row.cells, cols) {
                            let cell = row.cells.get(c);
                            if cell.is_some_and(|cell| !cell.h_merge && !cell.v_merge) {
                                hits.push(
                                    Rect::new(
                                        rect.x + 1 + c as u16 * stride,
                                        rect.y + 1 + r as u16,
                                        stride * n as u16 - 1,
                                        1,
                                    ),
                                    TableCell(shape.id, r, c),
                                );
                            }
                        }
                    }
                }
            }
        }
        let anim_badge = view
            .active_animations
            .iter()
            .position(|a| a.target_shape_id == shape.id)
            .filter(|_| badges)
            .map(|n| format!("[{}]", n + 1));
        let indent = match &anim_badge {
            Some(tag) if rect.y == inner.y && rect.x < inner.x + tag.width() as u16 => {
                tag.width() as u16 + 1
            }
            _ => 0,
        };
        for (idx, (mut row, (id, line))) in rect.rows().zip(lines).enumerate() {
            if idx == 0 && indent > 0 && row.width > indent {
                row.x += indent;
                row.width -= indent;
            }
            paint_row(buf, row, &line, style);
            if !show && id != shape.id {
                hits.push(row, CanvasShape(id))
            }
        }
        if let Some(tag) = anim_badge {
            let w = tag.width() as u16;
            let pill = view.styles.brand_pill_style(false);
            let at = if rect.y > inner.y {
                Rect::new(rect.x, rect.y - 1, w.min(inner.right() - rect.x), 1)
            } else if rect.x >= inner.x + w {
                Rect::new(rect.x - w, rect.y, w, 1)
            } else {
                Rect::new(rect.x, rect.y, w.min(rect.width), 1)
            };
            paint_row(buf, at, &tag, pill);
        }
    }
    // Resize corners and the rotate knob of the primary selection.
    if let Some((id, r)) = handles {
        // Just outside the shape where the card has room, so its text stays readable.
        let style = view.styles.brand_pill_style(false);
        let (left, top) = (
            r.x.saturating_sub(1).max(inner.x),
            r.y.saturating_sub(1).max(inner.y),
        );
        let (right, bottom) = (
            r.right().min(inner.right() - 1),
            r.bottom().min(inner.bottom() - 1),
        );
        for (x, y, handle) in [
            (left, top, ResizeHandle::NW),
            (right, top, ResizeHandle::NE),
            (left, bottom, ResizeHandle::SW),
            (right, bottom, ResizeHandle::SE),
        ] {
            buf[(x, y)].set_symbol("▪").set_style(style);
            hits.push(Rect::new(x, y, 1, 1), TextShapeHandle(id, handle));
        }
        let knob = (r.x + r.width / 2, top);
        buf[knob].set_symbol("↻").set_style(style);
        hits.push(Rect::new(knob.0, knob.1, 1, 1), TextShapeRotate(id));
    }
}

/// The slide sorter: a card per slide, each section under its header.
fn sorter(buf: &mut Buffer, view: &StudioFrameView<'_>, hits: &mut Hits, area: Rect) {
    let s = &view.styles;
    let ko = view.ui.ko;
    if area.width < 4 || area.height < 3 {
        return;
    }
    let cols = (area.width / 22).max(1);
    let (cw, ch) = (area.width / cols, area.height.min(4));
    let sections = view.deck.sections();
    let (mut x, mut y) = (area.x, area.y);
    for slide in view.deck.slides().iter().skip(view.ui.sorter_scroll) {
        if let Some((i, section)) = (sections.iter().enumerate())
            .find(|(_, sec)| sec.slide_ids.first() == Some(&slide.slide_id))
        {
            if x != area.x {
                (x, y) = (area.x, y + ch);
            }
            if y >= area.bottom() {
                break;
            }
            let row = Rect::new(area.x, y, area.width, 1);
            let label = format!(" ▾ {}", inline(&section.name));
            let label = truncate_width(&label, row.width.into());
            paint_row(buf, row, &label, s.accent_bold_style());
            hits.push(row, SorterSection(i));
            y += 1;
        }
        if x + cw > area.right() {
            (x, y) = (area.x, y + ch);
        }
        if y + ch > area.bottom() {
            break;
        }
        let card = Rect::new(x, y, cw.saturating_sub(1).max(1), ch);
        let selected = slide.index == view.active_slide_index
            || view.ui.selected_slide_ids.contains(&slide.slide_id);
        let hidden = match (slide.hidden, ko) {
            (false, _) => "",
            (true, true) => " [숨김]",
            (true, false) => " [H]",
        };
        Block::bordered()
            .title(format!(" {}{hidden} ", slide.index + 1))
            .border_style(if selected {
                s.nav_selection()
            } else {
                s.secondary_style()
            })
            .render(card, buf);
        let inner = card.inner(Margin::new(1, 1));
        let title = inline(untitled(slide.title.as_deref(), ko));
        let look = if slide.hidden {
            s.muted_style()
        } else {
            s.primary_style()
        };
        let row = Rect {
            height: inner.height.min(1),
            ..inner
        };
        paint_row(buf, row, &truncate_width(&title, row.width.into()), look);
        hits.push(card, SorterSlide(slide.slide_id));
        x += cw;
    }
}

/// The master view's canvas: the part's name over its shapes, dashed.
fn master_canvas(buf: &mut Buffer, view: &StudioFrameView<'_>, hits: &mut Hits, area: Rect) {
    let s = &view.styles;
    let size = &view.deck.summary().slide_size;
    let page = (size.cx_emu as f32 / 12700., size.cy_emu as f32 / 12700.);
    let card = stage(area, size.cx_emu as f32, size.cy_emu as f32, view.cell_px);
    if card.is_empty() {
        return;
    }
    let parts = super::filmstrip::master_parts(view.deck);
    let name = (parts.iter())
        .find(|p| view.ui.master_part.as_deref() == Some(p.part.as_str()))
        .or(parts.first())
        .map_or_else(String::new, |p| {
            if p.layout {
                inline(layout_label(&p.name, view.ui.ko)).into_owned()
            } else {
                inline(&p.name).into_owned()
            }
        });
    let paper = Style::default()
        .bg(Color::Rgb(250, 249, 246))
        .fg(Color::Rgb(39, 45, 60));
    fill_surface(buf, card, paper);
    Block::bordered()
        .title(format!(" {name} "))
        .border_style(Style::default().fg(Color::Rgb(149, 155, 167)))
        .render(card, buf);
    let inner = card.inner(Margin::new(1, 1));
    for shape in view.master_shapes.unwrap_or_default() {
        let Some(t) = shape.effective_xfrm.or(shape.raw_xfrm) else {
            continue;
        };
        let rect = project(inner, page, t);
        if rect.is_empty() {
            continue;
        }
        let selected = view.ui.selected_shape_id == Some(shape.id)
            || view.manip.selected_ids.contains(&shape.id);
        let look = if selected {
            s.nav_selection()
        } else {
            Style::default().fg(Color::Rgb(104, 112, 128))
        };
        Block::bordered()
            .border_set(DASHED)
            .border_style(look)
            .title(inline(&shape.name).into_owned())
            .render(rect, buf);
        hits.push(rect, CanvasShape(shape.id));
    }
}

/// The first text run's color, bold and italic as `SlideScene` text resolves
/// them from the run, its paragraph and the placeholder or default levels.
fn run_look(inherit: &Inheritance, shape: &ShapeNode) -> Option<([u8; 4], bool, bool)> {
    let ShapeKind::Shape {
        text: Some(body), ..
    } = &shape.kind
    else {
        return None;
    };
    let (para, run) = (body.paragraphs.iter())
        .find_map(|p| Some((p, p.runs.iter().find(|r| !r.text.is_empty())?)))?;
    let own = inherit.placeholders.iter().find(|p| p.shape_id == shape.id);
    let levels = &own.map_or(&inherit.default_style, |p| &p.styles).levels;
    let styles = [
        &run.style,
        &para.style,
        &levels[usize::from(para.level).min(8)],
    ];
    let flag =
        |f: fn(&TextStyle) -> Option<bool>| styles.iter().find_map(|s| f(s)).unwrap_or(false);
    let fill = styles.iter().find_map(|s| match &s.fill {
        Some(FillSpec::Solid(c)) => Some(c.clone()),
        _ => None,
    });
    let spec = fill.unwrap_or(ColorSpec::Scheme("tx1".into(), vec![]));
    let c = inherit
        .theme
        .resolve(&spec, &inherit.color_map, None)
        .unwrap_or_default();
    Some(([c.r, c.g, c.b, 255], flag(|s| s.bold), flag(|s| s.italic)))
}

pub(super) fn layout_label(name: &str, ko: bool) -> &str {
    if !ko {
        return match name {
            "TitleAndContent" => "Title & Content",
            "SectionHeader" => "Section Header",
            "TwoContent" => "Two Content",
            _ => name,
        };
    }
    match name {
        "Title" | "Title Slide" => "제목 슬라이드",
        "TitleAndContent" | "Title and Content" => "제목 및 내용",
        "TwoContent" | "Two Content" => "콘텐츠 두 개",
        "Blank" => "빈 화면",
        "SectionHeader" | "Section Header" => "구역 머리글",
        _ => name,
    }
}

fn status(buf: &mut Buffer, view: &StudioFrameView<'_>, hits: &mut Hits) {
    let s = &view.styles;
    let area = view.layout.status;
    let Some(mut row) = area.rows().next() else {
        return;
    };
    buf.set_style(area, s.surface_bar_style());
    let ko = view.ui.ko;
    let normal = s.primary_style();
    let theme = match (ko, view.ui.dark) {
        (true, true) => "다크",
        (true, false) => "라이트",
        (false, true) => "Dark",
        _ => "Light",
    };
    let layout = if view.active_layout_name.is_empty() {
        ActionId::LayoutGallery.label(ko)
    } else {
        layout_label(&view.active_layout_name, ko)
    };
    let layout = truncate_width(&inline(layout), 16);
    let controls = [
        (layout.as_str(), s.tag_pill_style(), StatusLayout),
        (
            if ko { "F5 재생" } else { "F5 Play" },
            s.accent_bold_style(),
            StatusPlay,
        ),
        (
            match (ko, view.f6_locked) {
                (true, true) => "텍스트 보기",
                (false, true) => "Text View",
                (true, false) => "텍스트 보기 · F6 픽셀",
                _ => "Text View · F6 Pixel",
            },
            normal,
            Action(ActionId::ToggleTextUi),
        ),
        (
            if view.ui.ime_hangul { "한" } else { "A" },
            if view.ui.ime_hangul {
                s.brand_pill_style(false)
            } else {
                s.keycap_style()
            },
            Action(ActionId::ToggleIme),
        ),
        (
            if ko { "한국어" } else { "EN" },
            s.keycap_style(),
            StatusLang,
        ),
        (theme, normal, StatusTheme),
    ];
    let label = format!(" {} ", slide_label(view));
    let w = label.width() as u16;
    paint_row(buf, columns(&mut row, w), &label, normal);
    // View modes, zoom and mouse capture at the right end when they fit beside the rest.
    let on = |yes: bool| {
        if yes {
            s.nav_selection()
        } else {
            s.keycap_style()
        }
    };
    let zoom = format!("{:.0}%", view.ui.zoom * 100.);
    let mouse = match (ko, view.ui.mouse_capture) {
        (true, true) => "마우스:켬",
        (true, false) => "마우스:끔",
        (false, true) => "Mouse:ON",
        (false, false) => "Mouse:OFF",
    };
    let mut extra: Vec<(&str, Style, Option<StudioHit>)> = [
        (ViewMode::Normal, "▭"),
        (ViewMode::SlideSorter, "▦"),
        (ViewMode::SlideMaster, "▤"),
        (ViewMode::Focus, "◻"),
    ]
    .map(|(mode, glyph)| {
        (
            glyph,
            on(view.ui.view_mode == mode),
            Some(StatusViewMode(mode)),
        )
    })
    .into();
    extra.extend([
        ("−", s.keycap_style(), Some(StatusZoomOut)),
        (zoom.as_str(), normal, None),
        ("+", s.keycap_style(), Some(StatusZoomIn)),
        (
            if ko { "맞춤" } else { "Fit" },
            on(view.ui.zoom_fit),
            Some(StatusZoomFit),
        ),
        (mouse, on(view.ui.mouse_capture), Some(StatusMouseCapture)),
    ]);
    let width = |label: &str| label.width() as u16 + 2;
    let extra_width = |label: &str| {
        let w = label.width() as u16;
        if w == 1 {
            2
        } else {
            w + 2
        }
    };
    let need: u16 = controls.iter().map(|c| width(c.0)).sum();
    let more: u16 = extra.iter().map(|e| extra_width(e.0)).sum();
    if row.width >= need + more {
        let mut right = trailing(&mut row, more);
        for (label, style, hit) in extra {
            let r = columns(&mut right, extra_width(label));
            paint_row(buf, r, &format!(" {label}"), style);
            if let Some(hit) = hit {
                hits.push(r, hit);
            }
        }
    }
    if let Some((message, level)) = &view.toast {
        let style = match level {
            ToastLevel::Error => s.error_style(),
            ToastLevel::Warning => s.warning_style(),
            ToastLevel::Success => s.success_style(),
            ToastLevel::Info => s.accent_bold_style(),
        };
        let toast = if area.height > 1 {
            Rect::new(area.x, area.bottom() - 1, area.width, 1)
        } else {
            let width = (message.width() as u16 + 1).min(row.width / 2);
            columns(&mut row, width)
        };
        paint_row(
            buf,
            toast,
            &truncate_width(message, toast.width.into()),
            style,
        );
    }
    buttons(buf, hits, row, &controls);
}

// The shared editor owns composition. A draw-only copy of its caret keeps this view immutable.
fn input(frame: &mut Frame<'_>, view: &StudioFrameView<'_>, field: Rect, multiline: bool) {
    if multiline {
        return edit_box(frame, view, field);
    }
    let draft = sanitize_terminal_text(match &view.ui.edit_mode {
        EditMode::Export(state) => &state.output_path,
        _ => view.draft,
    });
    let mut editor = Editor::new(view.editor.hangul);
    editor.caret = view.editor.caret.min(draft.len());
    editor.draw(
        frame.buffer_mut(),
        field,
        &draft,
        &FrameStyles::from_semantic(&view.styles),
        true,
        multiline,
    );
    if let Some(cursor) = editor.cursor {
        frame.set_cursor_position(cursor);
    }
}

thread_local! {
    static EDIT_SCROLL: std::cell::Cell<u16> = const { std::cell::Cell::new(0) };
}

struct WrappedEdit {
    glyphs: Vec<(u16, u16, usize, char, u16)>,
    row_ends: Vec<usize>,
    last_row: u16,
    cursor: (u16, u16),
}

fn wrap_edit_box(draft: &str, width: u16, caret: usize) -> WrappedEdit {
    use unicode_width::UnicodeWidthChar;
    let width = width.max(1);
    let mut glyphs = vec![];
    let mut row_ends = vec![];
    let (mut row, mut col, mut cursor) = (0u16, 0u16, None);
    for (at, c) in draft.char_indices() {
        if c == '\n' {
            if at == caret {
                cursor = Some((row, col));
            }
            row_ends.push(at);
            (row, col) = (row + 1, 0);
            continue;
        }
        // Control characters have no width and are not drawn.
        let w = c.width().unwrap_or(0) as u16;
        if col + w > width && col > 0 {
            row_ends.push(at);
            (row, col) = (row + 1, 0);
        }
        if at == caret {
            cursor = Some((row, col));
        }
        if w > 0 {
            glyphs.push((row, col, at, c, w));
        }
        col += w;
    }
    row_ends.push(draft.len());
    let (crow, ccol) = cursor.unwrap_or((row, col));
    WrappedEdit {
        glyphs,
        row_ends,
        last_row: row,
        cursor: (crow, ccol.min(width - 1)),
    }
}

/// Byte offset in `draft` for a terminal cell click/drag inside `edit_box`, scrolling
/// when the pointer drags above or below `field`.
pub(super) fn edit_box_offset(draft: &str, field: Rect, col: u16, row_y: u16) -> usize {
    if field.is_empty() {
        return draft.len();
    }
    let wrapped = wrap_edit_box(draft, field.width, draft.len());
    let (glyphs, row_ends, last_row) = (wrapped.glyphs, wrapped.row_ends, wrapped.last_row);
    let max_top = (last_row + 1).saturating_sub(field.height);
    let target_row = EDIT_SCROLL.with(|cell| {
        let top = cell.get().min(max_top);
        if row_y < field.y {
            let next = top.saturating_sub(field.y - row_y);
            cell.set(next);
            next
        } else if row_y >= field.bottom() {
            let next = (top + (row_y - field.bottom()) + 1).min(max_top);
            cell.set(next);
            (next + field.height - 1).min(last_row)
        } else {
            (top + (row_y - field.y)).min(last_row)
        }
    });
    let target_col = col.saturating_sub(field.x);
    for (r, c, at, _, w) in glyphs {
        if r == target_row && target_col < c + w {
            return at;
        }
    }
    row_ends
        .get(usize::from(target_row))
        .copied()
        .unwrap_or(draft.len())
}

/// The draft wrapped to `field` with its selection, caret and composing syllable underlined.
fn edit_box(frame: &mut Frame<'_>, view: &StudioFrameView<'_>, field: Rect) {
    if field.is_empty() {
        return;
    }
    let s = &view.styles;
    let draft = view.draft;
    let caret = draft.floor_char_boundary(view.editor.caret);
    let selection = (view.manip.text_draft.as_ref())
        .and_then(|d| d.selection)
        .map(|(a, b)| a.min(b)..a.max(b));
    let composing = (view.preedit.as_deref())
        .filter(|p| draft[..caret].ends_with(p))
        .map(|p| caret - p.len()..caret);
    let wrapped = wrap_edit_box(draft, field.width, caret);
    let (glyphs, last_row, (crow, ccol)) = (wrapped.glyphs, wrapped.last_row, wrapped.cursor);
    let max_top = (last_row + 1).saturating_sub(field.height);
    let top = EDIT_SCROLL.with(|cell| {
        let mut t = cell.get().min(max_top);
        if crow < t {
            t = crow;
        } else if crow >= t + field.height {
            t = crow + 1 - field.height;
        }
        cell.set(t);
        t
    });
    let buf = frame.buffer_mut();
    fill_surface(buf, field, s.composer_style());
    for (r, c, at, ch, w) in glyphs {
        if r < top || r - top >= field.height {
            continue;
        }
        let mut style = s.composer_style();
        if selection.as_ref().is_some_and(|sel| sel.contains(&at)) {
            style = s.nav_selection();
        }
        if composing.as_ref().is_some_and(|p| p.contains(&at)) {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        let symbol = ch.encode_utf8(&mut [0; 4]).to_owned();
        buf.set_stringn(field.x + c, field.y + r - top, symbol, w.into(), style);
    }
    frame.set_cursor_position((field.x + ccol, field.y + crow - top));
}

fn notes(frame: &mut Frame<'_>, view: &StudioFrameView<'_>, hits: &mut Hits, area: Rect) {
    let Some(divider) = area.rows().next() else {
        return;
    };
    let s = &view.styles;
    let label = if view.ui.ko {
        " ▾ 발표자 노트 "
    } else {
        " ▾ Speaker notes "
    };
    let editing = matches!(
        view.ui.edit_mode,
        EditMode::InlineText { is_notes: true, .. }
    );
    // A rule to drag the pane by, with its title to edit the notes.
    let rule = format!("─{label}{}", "─".repeat(divider.width.into()));
    paint_row(frame.buffer_mut(), divider, &rule, s.title(editing));
    hits.push(divider, NotesDivider);
    let title = (label.width() as u16 + 1).min(divider.width);
    hits.push(
        Rect {
            width: title,
            ..divider
        },
        Action(ActionId::EditNotes),
    );
    if editing {
        let save = if view.ui.ko { "[저장]" } else { "[Save]" };
        let w = divider.width.min(save.width() as u16);
        let pill = Rect::new(divider.right() - w, divider.y, w, 1);
        paint_row(frame.buffer_mut(), pill, save, s.brand_pill_style(false));
        hits.push(pill, NotesSave);
    }
    let field = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
    hits.push(field, NotesArea);
    if editing {
        input(frame, view, field, true);
    } else {
        let text = sanitize_terminal_text(&view.active_notes);
        frame.render_widget(
            Paragraph::new(text)
                .scroll((view.ui.notes_scroll as u16, 0))
                .wrap(Wrap { trim: false })
                .style(s.composer_style()),
            field,
        );
    }
}

fn export(
    frame: &mut Frame<'_>,
    view: &StudioFrameView<'_>,
    hits: &mut Hits,
    mut area: Rect,
    state: &super::ExportDialogState,
) {
    use super::export_dialog::{export_hit_id, ExportHit as Hit};
    use crate::export::PdfLayout::*;
    let ko = view.ui.ko;
    let s = &view.styles;
    let hit = |id| ModalItem(export_hit_id(id));
    let active = |yes| {
        if yes {
            s.nav_selection()
        } else {
            s.keycap_style()
        }
    };
    // Same order as the pixel dialog's format row.
    let formats = if ko {
        ["PDF", "PNG", "마크다운", "인쇄", "HTML", "SVG"]
    } else {
        ["PDF", "PNG", "Markdown", "Print", "HTML", "SVG"]
    };
    // Show 3-up between 2-up and 4-up while keeping ExportHit::PdfLayout(5) for Handout3.
    let layouts: [(usize, crate::export::PdfLayout, &str); 6] = if ko {
        [
            (0, Deck, "슬라이드"),
            (1, Notes, "노트"),
            (2, Handout2, "2쪽"),
            (5, Handout3, "3쪽"),
            (3, Handout4, "4쪽"),
            (4, Handout6, "6쪽"),
        ]
    } else {
        [
            (0, Deck, "Slides"),
            (1, Notes, "Notes"),
            (2, Handout2, "2-up"),
            (5, Handout3, "3-up"),
            (3, Handout4, "4-up"),
            (4, Handout6, "6-up"),
        ]
    };
    let mut row_buttons = |items: &[(&str, bool, Hit)]| {
        let built: Vec<_> = items
            .iter()
            .map(|&(label, on, id)| (label, active(on), hit(id)))
            .collect();
        buttons(frame.buffer_mut(), hits, rows(&mut area, 1), &built);
    };
    let format_items: Vec<_> = formats
        .iter()
        .enumerate()
        .map(|(i, &label)| (label, i == state.format_idx, Hit::Format(i)))
        .collect();
    row_buttons(&format_items);
    let layout_items: Vec<_> = layouts
        .iter()
        .map(|&(idx, layout, label)| (label, layout == state.layout, Hit::PdfLayout(idx)))
        .collect();
    row_buttons(&layout_items);
    let dpi_items = [96, 150, 300]
        .iter()
        .enumerate()
        .zip(["96 DPI", "150 DPI", "300 DPI"])
        .map(|((i, &v), label)| (label, v == state.dpi, Hit::Dpi(i)))
        .collect::<Vec<_>>();
    row_buttons(&dpi_items);
    let toggle = rows(&mut area, 1);
    let label = format!(
        "[{}] {}",
        if state.overwrite { "×" } else { " " },
        if ko { "덮어쓰기" } else { "Overwrite" }
    );
    paint_row(frame.buffer_mut(), toggle, &label, active(state.overwrite));
    hits.push(toggle, hit(Hit::Overwrite));
    let mut path = rows(&mut area, 1);
    paint_row(
        frame.buffer_mut(),
        columns(&mut path, 6),
        if ko { "경로" } else { "Path" },
        s.secondary_style(),
    );
    hits.push(path, ModalInput);
    hits.push(path, hit(Hit::Path));
    input(frame, view, path, false);
    let mut footer = area;
    let n = area.height.saturating_sub(1);
    let status = rows(&mut footer, n);
    if let Some(message) = &state.status_msg {
        let msg = if ko && message.eq_ignore_ascii_case("writes disabled by --read-only") {
            "읽기 전용입니다"
        } else {
            message
        };
        frame.render_widget(
            Paragraph::new(inline(msg))
                .style(s.error_style())
                .wrap(Wrap { trim: false }),
            status,
        );
    }
    let cancel = (
        if ko { "취소" } else { "Cancel" },
        s.keycap_style(),
        hit(Hit::Cancel),
    );
    if state.format_idx == 3 {
        // Printing leads with saving the PDF, as the pixel dialog's Ctrl+S button does.
        let save_pdf = ModalItem(super::export_dialog::SAVE_PDF);
        let print = ActionId::PrintDeck.label(ko);
        buttons(
            frame.buffer_mut(),
            hits,
            footer,
            &[
                (
                    if ko { "PDF로 저장" } else { "Save PDF" },
                    s.brand_pill_style(false),
                    save_pdf,
                ),
                (print, s.keycap_style(), hit(Hit::Submit)),
                cancel,
            ],
        );
        return;
    }
    let submit = if ko { "내보내기" } else { "Export" };
    buttons(
        frame.buffer_mut(),
        hits,
        footer,
        &[
            (submit, s.brand_pill_style(false), hit(Hit::Submit)),
            cancel,
        ],
    );
}

fn modal(
    frame: &mut Frame<'_>,
    view: &StudioFrameView<'_>,
    hits: &mut Hits,
    help_scroll: usize,
    canvas: Rect,
) {
    let s = &view.styles;
    let area = frame.area();
    let ko = view.ui.ko;
    let mode = &view.ui.edit_mode;
    if matches!(mode, EditMode::Normal)
        || matches!(mode, EditMode::InlineText { is_notes: true, .. })
            && view.layout.notes.height > 1
    {
        return;
    }
    if !matches!(mode, EditMode::InlineText { .. }) {
        hits.push(area, ModalBackdrop);
    }
    let (title, height) = match mode {
        EditMode::ThemePicker => {
            if let Some(state) = view.theme_picker {
                let hovered = match view.ui.hover {
                    Some(ThemePickerRow(i)) => Some(i),
                    _ => None,
                };
                let mut state = state.clone();
                let layout = bitefoundry_theme::draw_theme_picker_layout(
                    frame,
                    area,
                    &mut state,
                    s.tokens(),
                    hovered,
                );
                hits.push(area, ThemePickerBackdrop);
                hits.push(layout.modal_area, ModalCard);
                for (i, row) in layout.row_rects {
                    hits.push(row, ThemePickerRow(i));
                }
            }
            return;
        }
        EditMode::Confirm(spec) => {
            let layout = render_confirm_modal_with_layout(frame.buffer_mut(), area, spec, s);
            hits.push(layout.modal, ModalCard);
            if ko && !layout.ok_button.is_empty() {
                let mut footer = layout.ok_button.union(layout.cancel_button);
                footer.x = layout.modal.x + 1;
                footer.width = layout.modal.width.saturating_sub(2);
                fill_surface(frame.buffer_mut(), footer, s.surface_bar_style());
                buttons(
                    frame.buffer_mut(),
                    hits,
                    footer,
                    &[
                        ("확인 (Y)", s.brand_pill_style(false), ModalConfirm(true)),
                        ("취소 (N)", s.keycap_style(), ModalConfirm(false)),
                    ],
                );
                return;
            }
            hits.push(layout.ok_button, ModalConfirm(true));
            hits.push(layout.cancel_button, ModalConfirm(false));
            return;
        }
        EditMode::Palette(state) => {
            let card = render_palette_modal(frame.buffer_mut(), area, state, s);
            hits.push(card, ModalCard);
            let inner = card.inner(Margin::new(1, 1));
            if inner.is_empty() {
                return;
            }
            let field = Rect::new(inner.x, inner.y, inner.width, 1);
            hits.push(field, ModalInput);
            if ko && state.query.is_empty() {
                fill_surface(frame.buffer_mut(), field, s.composer_style());
                paint_row(frame.buffer_mut(), field, " > 명령 검색…", s.muted_style());
            }
            let col = (3 + state.query[..state.query.floor_char_boundary(view.editor.caret)]
                .width())
            .min(inner.width as usize - 1);
            frame.set_cursor_position((inner.x + col as u16, inner.y));
            let indices = state.filtered_indices();
            if ko && indices.is_empty() && inner.height > 2 {
                let row = Rect::new(inner.x, inner.y + 2, inner.width, 1);
                fill_surface(frame.buffer_mut(), row, s.surface_bar_style());
                paint_row(frame.buffer_mut(), row, " 검색 결과 없음", s.muted_style());
            }
            let visible = inner.height.saturating_sub(2) as usize;
            let offset = selection_offset(state.selected, indices.len(), visible, 0);
            for (row, index) in inner.rows().skip(2).zip(indices.into_iter().skip(offset)) {
                if ko {
                    let style = if state.selected_entry_index() == Some(index) {
                        s.nav_selection()
                    } else {
                        s.primary_style()
                    };
                    fill_surface(frame.buffer_mut(), row, style);
                    let action = &state.entries[index];
                    paint_row(
                        frame.buffer_mut(),
                        row,
                        &format!(" {}  {}", action.label, action.shortcut),
                        style,
                    )
                }
                hits.push(row, ModalItem(index));
            }
            return;
        }
        EditMode::InlineText {
            label,
            is_notes: false,
            shape_id,
        } if canvas.height >= 3 => {
            // Over the edited shape, tall enough for the draft's lines.
            let over = shape_id
                .and_then(|id| hits.find_rect(|h| *h == CanvasShape(id)))
                .or_else(|| {
                    let [x, y, w, h] = super::canvas_edit::active_placeholder_rect()?;
                    let size = &view.deck.summary().slide_size;
                    let page = (size.cx_emu as f32 / 12700., size.cy_emu as f32 / 12700.);
                    let card = stage(canvas, size.cx_emu as f32, size.cy_emu as f32, view.cell_px);
                    let inner = card.inner(Margin::new(1, 1));
                    let r = project(
                        inner,
                        page,
                        Transform2D {
                            off_x: (x * 12700.).round() as i64,
                            off_y: (y * 12700.).round() as i64,
                            ext_cx: (w * 12700.).round() as i64,
                            ext_cy: (h * 12700.).round() as i64,
                            ..Default::default()
                        },
                    );
                    (!r.is_empty()).then_some(r)
                })
                .unwrap_or(Rect {
                    height: 3.min(canvas.height.saturating_sub(2)).max(1),
                    ..canvas
                });
            let lines = view.draft.split('\n').count().max(1) as u16;
            let width = (over.width + 2).max(24).min(canvas.width);
            let height = (over.height.max(lines) + 2).clamp(3, canvas.height.min(12));
            let card = Rect::new(
                over.x
                    .saturating_sub(1)
                    .clamp(canvas.x, canvas.right() - width),
                over.y
                    .saturating_sub(1)
                    .clamp(canvas.y, canvas.bottom() - height),
                width,
                height,
            );
            let hint = match (view.ui.table_cell.is_some(), ko) {
                (_, true) if super::popovers::active(view) => " Enter 적용 · Esc 취소 ",
                (_, false) if super::popovers::active(view) => " Enter apply · Esc cancel ",
                (true, true) => " Tab/Shift+Tab 셀 이동 · Enter 완료 · Esc 취소 ",
                (true, false) => " Tab/Shift+Tab move · Enter done · Esc cancel ",
                (false, true) => " Enter 줄바꿈 · Ctrl/Alt+Enter 완료 · Esc 취소 ",
                (false, false) => " Enter newline · Ctrl/Alt+Enter done · Esc cancel ",
            };
            fill_surface(frame.buffer_mut(), card, s.surface_bar_style());
            frame.render_widget(
                Block::bordered()
                    .title(label.as_str())
                    .title_bottom(hint)
                    .border_style(s.accent_bold_style()),
                card,
            );
            let field = card.inner(Margin::new(1, 1));
            hits.push(card, ModalCard);
            if !super::popovers::active(view) && card.width > 12 {
                let done = if ko { "[완료]" } else { "[Done]" };
                let w = done.width() as u16;
                let pill = Rect::new(card.right() - w - 1, card.y, w, 1);
                paint_row(frame.buffer_mut(), pill, done, s.brand_pill_style(false));
                hits.push(pill, NotesSave);
            }
            hits.push(field, ModalInput);
            input(frame, view, field, true);
            return;
        }
        EditMode::InlineText { label, .. } => (label.as_str(), 12),
        EditMode::OpenPath => (ActionId::OpenDeck.label(ko), 3),
        EditMode::SaveAs => (ActionId::SaveAs.label(ko), 3),
        EditMode::InsertPicturePath => (ActionId::InsertPicture.label(ko), 3),
        EditMode::InsertLinkUrl => (ActionId::InsertHyperlink.label(ko), 3),
        EditMode::Export(state) => (super::export_dialog::title(state, ko), 12),
        EditMode::Help => (ActionId::OpenHelp.label(ko), 24),
        EditMode::Normal => unreachable!(),
        EditMode::Dialog(state) => {
            return super::dialogs::paint_dialog_text(frame, area, s, state, view.editor, hits);
        }
    };
    apply_backdrop_scrim(frame.buffer_mut(), area, s.tokens());
    let card = centered_modal_rect(area, 70, height);
    hits.push(card, ModalCard);
    let inner = draw_elevated_card(
        frame.buffer_mut(),
        card,
        title,
        None,
        &FrameStyles::from_semantic(s),
    );
    if let EditMode::Export(state) = mode {
        export(frame, view, hits, inner, state);
    } else if matches!(mode, EditMode::Help) {
        let shortcuts: Vec<_> = actions::ACTIONS
            .iter()
            .filter(|a| !a.shortcut.is_empty())
            .collect();
        let count = if inner.width >= 60 { 2 } else { 1 };
        let mut cols = inner;
        let mut height = usize::from(inner.height);
        let mut start = 0;
        if shortcuts.len() > height * count && height > 1 {
            height -= 1;
            cols.height -= 1;
            let visible = height * count;
            start = help_scroll.min(shortcuts.len() - visible);
            let footer = Rect::new(inner.x, cols.bottom(), inner.width, 1);
            let label = if ko { "단축키" } else { "Shortcuts" };
            let hint = if ko {
                "↑/↓ 스크롤"
            } else {
                "↑/↓ scroll"
            };
            paint_row(
                frame.buffer_mut(),
                footer,
                &format!(
                    " {label} {}–{} / {} · {hint}",
                    start + 1,
                    start + visible,
                    shortcuts.len()
                ),
                s.muted_style(),
            );
        }
        let left = columns(&mut cols, inner.width / count as u16);
        let right = if count == 2 { cols } else { Rect::ZERO };
        for (row, action) in left
            .rows()
            .chain(right.rows())
            .zip(shortcuts.iter().skip(start))
        {
            let label = format!(" {:<12} {}", action.shortcut, action.label(ko));
            paint_row(frame.buffer_mut(), row, &label, s.primary_style());
            hits.push(row, ModalItem(action.id as usize));
        }
    } else {
        hits.push(inner, ModalInput);
        input(
            frame,
            view,
            inner,
            matches!(mode, EditMode::InlineText { .. }),
        );
    }
}

pub fn popover_items(view: &StudioFrameView<'_>, hits: &Hits) -> Vec<String> {
    use super::chrome::Choice;
    let ko = view.ui.ko;
    super::chrome::popover_items(view, hits, None)
        .into_iter()
        .map(|choice| match choice {
            Choice::Action(a) => a.label(ko).into(),
            Choice::Layout(i) => inline(layout_label(
                view.deck.layouts()[i]
                    .name
                    .as_deref()
                    .unwrap_or(ActionId::LayoutGallery.label(ko)),
                ko,
            ))
            .into_owned(),
            Choice::Theme(i) if ko => [
                "코랄",
                "네이비",
                "다크 슬레이트",
                "에메랄드",
                "따뜻한 미니멀",
            ][i]
                .into(),
            Choice::Theme(i) => bitefoundry_pptx::builtin_themes()[i].0.into(),
            Choice::Font(name) => name,
            Choice::FontSize(sz) => (sz as f32 / 100.).to_string(),
            Choice::ShapePreset(preset) => super::popovers::SHAPE_GALLERY
                .iter()
                .find(|i| i.preset == preset)
                .map_or(preset, |i| if ko { i.label_ko } else { i.label_en })
                .into(),
            Choice::TableStyle(i) => super::popovers::table_style_presets()[i].1.into(),
            Choice::Paste(i) => {
                let (en, kr) = super::popovers::PASTE_SPECIAL[i];
                if ko { kr } else { en }.into()
            }
            Choice::Color(Some([r, g, b])) => format!("#{r:02X}{g:02X}{b:02X}"),
            Choice::Color(None) => match (view.ui.active_popover, ko) {
                (Some(RibbonPopover::ColorPicker(super::ColorTarget::Text)), true) => "자동",
                (Some(RibbonPopover::ColorPicker(super::ColorTarget::Text)), false) => "Auto",
                (_, true) => "없음",
                _ => "None",
            }
            .into(),
        })
        .collect()
}

fn popover(frame: &mut Frame<'_>, view: &StudioFrameView<'_>, hits: &mut Hits, pop: RibbonPopover) {
    use super::{chrome::Choice, ColorTarget};
    use RibbonPopover as Menu;
    let items = popover_items(view, hits);
    let choices = super::chrome::popover_items(view, hits, None);
    let area = frame.area();
    let fonts = matches!(pop, Menu::FontPicker);
    let swatches = matches!(pop, Menu::ColorPicker(_));
    let label_w = items.iter().map(|s| s.width()).max().unwrap_or(0);
    let width = (label_w + 4 + if swatches { 3 } else { 0 })
        .max(if fonts { 24 } else { 0 })
        .min(area.width.into()) as u16;
    let height = (items.len() + 2 + usize::from(fonts)).min(area.height.into()) as u16;
    // Under the ribbon button that opened it.
    let below = |id| {
        let x = hits.find_rect(|h| *h == Action(id)).map(|r| r.x);
        (
            x.unwrap_or(view.layout.left.right()),
            view.layout.top.bottom(),
        )
    };
    let (x, y) = match pop {
        Menu::ContextMenu { x, y, .. } => (x, y),
        Menu::Overflow => (area.right() - width, view.layout.top.bottom()),
        Menu::LayoutGallery => below(ActionId::LayoutGallery),
        Menu::ThemeGallery => below(ActionId::ThemeGallery),
        Menu::ShapeGallery => below(ActionId::ShapeGallery),
        Menu::ArrangeMenu => below(ActionId::ArrangeMenu),
        Menu::FontPicker => below(ActionId::FontFamily),
        Menu::FontSizePicker => below(ActionId::FontSize),
        Menu::ColorPicker(ColorTarget::Text) => below(ActionId::TextColor),
        Menu::ColorPicker(ColorTarget::Fill) => below(ActionId::ShapeFill),
        Menu::ColorPicker(ColorTarget::Outline) => below(ActionId::ShapeOutline),
        Menu::TableGridPicker { .. } => below(ActionId::InsertTable),
        Menu::TableStylePicker => below(ActionId::TableStyleGallery),
        Menu::PasteSpecialMenu => below(ActionId::PasteSpecial),
    };
    let card = Rect::new(
        x.clamp(area.x, area.right() - width),
        y.clamp(area.y, area.bottom() - height),
        width,
        height,
    );
    hits.push(area, ModalBackdrop);
    hits.push(card, ModalCard);
    fill_surface(frame.buffer_mut(), card, view.styles.surface_bar_style());
    frame.render_widget(
        Block::bordered().border_style(view.styles.accent_bold_style()),
        card,
    );
    let mut inner = card.inner(Margin::new(1, 1));
    if fonts && !inner.is_empty() {
        let field = rows(&mut inner, 1);
        let filter = format!(" / {}_", inline(&view.ui.font_filter));
        paint_row(
            frame.buffer_mut(),
            field,
            &filter,
            view.styles.composer_style(),
        );
        hits.push(field, PopoverSearchInput);
    }
    let offset = selection_offset(
        view.ui.popover_selected,
        items.len(),
        inner.height as usize,
        0,
    );
    for (row, (i, label)) in inner.rows().zip(items.into_iter().enumerate().skip(offset)) {
        let hit = if matches!(pop, Menu::ContextMenu { .. }) {
            ContextMenuItem(i)
        } else {
            PopoverItem(i)
        };
        let style = if view.ui.popover_selected == i || view.ui.hover == Some(hit) {
            view.styles.nav_selection()
        } else {
            view.styles.primary_style()
        };
        let buf = frame.buffer_mut();
        if let Some(Choice::Color(rgb)) = choices.get(i).filter(|_| swatches) {
            paint_row(buf, row, &format!("    {label}"), style);
            if let Some([r, g, b]) = *rgb {
                let swatch = Rect::new(row.x + 1, row.y, row.width.saturating_sub(1).min(2), 1);
                buf.set_style(swatch, Style::default().bg(Color::Rgb(r, g, b)));
            }
        } else {
            paint_row(buf, row, &format!(" {label}"), style);
        }
        hits.push(row, hit);
    }
}

pub fn draw_text_ui(
    frame: &mut Frame<'_>,
    view: &StudioFrameView<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    draw_text_ui_scrolled(frame, view, hits, 0);
}

/// Scroll offset is the first shortcut shown when the help card cannot fit the full list.
pub fn draw_text_ui_scrolled(
    frame: &mut Frame<'_>,
    view: &StudioFrameView<'_>,
    hits: &mut Hits,
    help_scroll: usize,
) {
    hits.clear();
    let area = frame.area();
    if area.is_empty() {
        return;
    }
    if matches!(view.ui.edit_mode, EditMode::InlineText { .. }) {
        hits.push(area, ModalBackdrop);
    }
    let mut layout = view.layout;
    // On compact screens share the canvas with the drawer so text stays readable.
    if view.ui.filmstrip_open
        && layout.left.width == layout.rail_cols
        && layout.right_drawer_overlay.is_none()
    {
        let extra = view
            .ui
            .filmstrip_width
            .unwrap_or(24)
            .min((area.width / 3).saturating_sub(layout.left.width));
        layout.left.width += extra;
        for panel in [&mut layout.canvas, &mut layout.notes] {
            let offset = extra.min(panel.width);
            panel.x += offset;
            panel.width -= offset;
        }
    }
    if let Some(drawer) = layout.right_drawer_overlay {
        for panel in [&mut layout.canvas, &mut layout.notes] {
            panel.width = drawer.x.saturating_sub(panel.x).min(panel.width);
        }
    }
    let buf = frame.buffer_mut();
    fill_surface(buf, area, view.styles.canvas_style());
    top(buf, view, hits);
    outline(buf, view, hits, layout.left);
    hits.push(layout.canvas, CanvasStage);
    match view.ui.view_mode {
        ViewMode::SlideSorter => sorter(buf, view, hits, layout.canvas),
        ViewMode::SlideMaster => master_canvas(buf, view, hits, layout.canvas),
        ViewMode::Normal | ViewMode::Focus => {
            slide_card(buf, view, hits, layout.canvas, view.scene)
        }
    }
    if view.ui.view_mode == ViewMode::Focus && !layout.canvas.is_empty() {
        let label = if view.ui.ko {
            "[집중 모드 끝내기 · Esc]"
        } else {
            "[Exit focus · Esc]"
        };
        let w = (label.width() as u16).min(layout.canvas.width);
        let r = Rect::new(layout.canvas.right() - w, layout.canvas.y, w, 1);
        paint_row(buf, r, label, view.styles.brand_pill_style(false));
        hits.push(r, FocusExit);
    }
    notes(frame, view, hits, layout.notes);
    if let Some(drawer) = view.right_drawer {
        let rect = layout.right_drawer_overlay.unwrap_or(layout.right_drawer);
        fill_surface(frame.buffer_mut(), rect, view.styles.canvas_style());
        if drawer.kind == super::DrawerKind::Format {
            super::format_drawer::render_text(frame, rect, view, hits);
        } else if let Some(render) = super::text_drawer(drawer.kind) {
            render(frame, rect, view, hits);
        } else if !rect.is_empty() {
            super::review_drawer::render_text_drawer(frame, rect, view, hits);
        }
    }
    status(frame.buffer_mut(), view, hits);
    if let Some(pop) = view
        .ui
        .active_popover
        .filter(|_| matches!(view.ui.edit_mode, EditMode::Normal))
    {
        popover(frame, view, hits, pop)
    }
    modal(frame, view, hits, help_scroll, layout.canvas);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        session::DeckSession,
        studio::{StudioApp, StudioLayout},
    };
    use ratatui::{backend::TestBackend, Terminal};

    fn draw(app: &mut StudioApp, w: u16, h: u16) -> anyhow::Result<(String, Hits)> {
        let area = Rect::new(0, 0, w, h);
        app.layout = StudioLayout::with_drawer(area, &app.ui, app.right_drawer.as_ref());
        app.ensure_scene(app.ui.selected_slide_id)?;
        let mut term = Terminal::new(TestBackend::new(w, h))?;
        let mut hits = Hits::new();
        term.draw(|frame| draw_text_ui(frame, &app.frame_view(), &mut hits))?;
        assert!(hits
            .entries()
            .iter()
            .all(|(r, _)| r.intersection(area) == *r));
        if area.is_empty() {
            assert!(hits.is_empty());
        }
        if w >= 40
            && matches!(
                app.ui.edit_mode,
                EditMode::InlineText { .. }
                    | EditMode::OpenPath
                    | EditMode::SaveAs
                    | EditMode::Palette(_)
            )
        {
            let cursor = term.get_cursor_position()?;
            assert!(area.contains(cursor) && cursor.y > 0);
        }
        let mut text = String::new();
        for row in area.rows() {
            let mut x = 0;
            while x < w {
                let symbol = term.backend().buffer()[(x, row.y)].symbol();
                text.push_str(symbol);
                x += symbol.width().max(1) as u16;
            }
            text.push('\n');
        }
        Ok((text, hits))
    }

    #[test]
    fn text_workspace_and_modals_fit_each_size() -> anyhow::Result<()> {
        let kr = DeckSession::open("tests/fixtures/deck_kr.pptx")?;
        for mut app in [
            StudioApp::new(kr, true, true),
            StudioApp::blank(false, true)?,
        ] {
            for (w, h) in [
                (0, 0),
                (2, 1),
                (4, 3),
                (5, 18),
                (40, 12),
                (80, 24),
                (160, 45),
            ] {
                let (text, hits) = draw(&mut app, w, h)?;
                if w >= 40 {
                    let has = |hit| hits.find_rect(|h| *h == hit).is_some();
                    for tab in RibbonTabId::ALL {
                        assert!(has(RibbonTab(tab)));
                    }
                    for a in actions::tab_actions(app.ui.active_tab) {
                        assert!(has(Action(a.id)) || has(RibbonOverflow));
                    }
                    assert!(has(FilmstripSlide(app.ui.selected_slide_id)) && has(CanvasStage));
                    for hit in [
                        StatusPlay,
                        Action(ActionId::ToggleTextUi),
                        StatusLang,
                        StatusTheme,
                        StatusLayout,
                    ] {
                        assert!(has(hit), "{hit:?}");
                    }
                    if w >= 80 {
                        assert!(has(Action(ActionId::EditNotes)) && has(NotesArea));
                        if app.ui.ko {
                            assert!(text.contains("매출") && text.contains("발표자 메모"));
                            assert!(hits.find_rect(|h| matches!(h, CanvasShape(_))).is_some());
                        }
                    }
                }
                for action in [
                    ActionId::EditTitle,
                    ActionId::EditNotes,
                    ActionId::OpenDeck,
                    ActionId::SaveAs,
                    ActionId::OpenPalette,
                    ActionId::OpenHelp,
                    ActionId::Quit,
                ] {
                    app.dirty = action == ActionId::Quit;
                    app.perform_action(action);
                    if matches!(app.ui.edit_mode, EditMode::InlineText { .. }) {
                        app.draft = "첫 줄\n수정 중".into();
                        app.editor.caret = app.draft.len();
                    }
                    let (text, hits) = draw(&mut app, w, h)?;
                    if w >= 40 {
                        if matches!(action, ActionId::EditNotes | ActionId::EditTitle) {
                            assert!(text.contains("수정"));
                        }
                        if action != ActionId::EditNotes || app.layout.notes.is_empty() {
                            assert_eq!(hits.hit(0, 0), Some(ModalBackdrop));
                            let card = hits.find_rect(|h| *h == ModalCard).unwrap();
                            assert_eq!(hits.hit(card.x, card.y), Some(ModalCard));
                        }
                        if let EditMode::Palette(state) = &app.ui.edit_mode {
                            let selected = state.selected_entry_index().unwrap();
                            let row = hits.find_rect(|h| *h == ModalItem(selected)).unwrap();
                            assert_eq!(hits.hit(row.x, row.y), Some(ModalItem(selected)));
                            assert!(text.contains(&state.entries[selected].label));
                        }
                        if action == ActionId::Quit && w >= 80 {
                            for yes in [false, true] {
                                let r = hits.find_rect(|h| *h == ModalConfirm(yes)).unwrap();
                                assert_eq!(hits.hit(r.x, r.y), Some(ModalConfirm(yes)));
                            }
                        }
                    }
                    app.cancel_inline_edit();
                    app.dirty = false;
                }
            }
        }
        Ok(())
    }

    #[test]
    fn ribbon_actions_and_collapsed_panes_follow_the_view() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(true, true)?;
        app.perform_action(ActionId::ToggleSlideHidden);
        app.perform_action(ActionId::ToggleTheme);
        for tab in RibbonTabId::ALL {
            app.ui.active_tab = tab;
            for (w, h) in [(80, 24), (120, 40), (160, 45)] {
                app.ui.active_popover = None;
                let (text, hits) = draw(&mut app, w, h)?;
                assert!(
                    text.contains("[숨김]") && text.contains("(제목 없음)"),
                    "{text}"
                );
                let overflow = hits.find_rect(|h| *h == RibbonOverflow).is_some();
                if tab == RibbonTabId::Home && w == 80 {
                    assert!(
                        overflow && text.contains('│') && text.contains('⋯'),
                        "{text}"
                    )
                }
                app.ui.active_popover = Some(RibbonPopover::Overflow);
                let items = popover_items(&app.frame_view(), &hits);
                assert_eq!(overflow, !items.is_empty());
                let (popup, more) = draw(&mut app, w, h)?;
                for a in actions::tab_actions(tab) {
                    if let Some(i) = items.iter().position(|s| s == a.label(true)) {
                        assert!(popup.contains(a.label(true)));
                        let r = more.find_rect(|h| *h == PopoverItem(i)).unwrap();
                        assert_eq!(more.hit(r.x, r.y), Some(PopoverItem(i)));
                    } else {
                        assert!(text.contains(a.label(true)), "{text}");
                        let r = hits.find_rect(|h| *h == Action(a.id)).unwrap();
                        assert_eq!(hits.hit(r.x, r.y), Some(Action(a.id)));
                    }
                }
            }
        }
        app.ui.active_popover = None;
        app.perform_action(ActionId::ToggleFilmstrip);
        app.perform_action(ActionId::ToggleNotesPane);
        app.ui.ribbon_collapsed = true;
        let (_, hits) = draw(&mut app, 80, 24)?;
        assert!(hits
            .find_rect(|h| matches!(h, FilmstripSlide(_) | NotesArea | RibbonTab(_)))
            .is_none());
        Ok(())
    }

    #[test]
    fn f6_keeps_selection_notes_and_live_draft() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(false, false)?;
        app.protocol = bitefoundry_media::TerminalImageProtocol::Kitty;
        app.perform_action(ActionId::NewSlide);
        app.perform_action(ActionId::EditNotes);
        app.draft = "발표자 메모".into();
        app.commit_inline_edit();
        super::super::popovers::table_grid_insert(&mut app, 3, 3)?;
        let slide = app.ui.selected_slide_id;
        let shape = app.ui.selected_shape_id.unwrap();
        app.perform_action(ActionId::ToggleTextUi);
        let (text, hits) = draw(&mut app, 80, 24)?;
        assert!(app.text_ui && text.contains("┌─") && text.contains("발표자 메모"));
        assert!(hits.find_rect(|h| *h == CanvasShape(shape)).is_some());
        app.perform_action(ActionId::ToggleTextUi);
        assert!(!app.text_ui);
        assert_eq!(app.ui.selected_slide_id, slide);
        assert_eq!(app.ui.selected_shape_id, Some(shape));
        app.perform_action(ActionId::EditNotes);
        app.editor.paste(&mut app.draft, " 초안", true);
        app.perform_action(ActionId::ToggleTextUi);
        assert!(draw(&mut app, 80, 24)?.0.contains("초안"));
        app.perform_action(ActionId::ToggleTextUi);
        assert_eq!(app.draft, "발표자 메모 초안");
        assert_eq!(app.active_notes_text(), "발표자 메모");
        assert_eq!(app.editor.caret, app.draft.len());
        assert!(matches!(
            app.ui.edit_mode,
            EditMode::InlineText { is_notes: true, .. }
        ));
        Ok(())
    }

    #[test]
    fn localized_stage_and_drawer_hits() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(true, true)?;
        app.protocol = bitefoundry_media::TerminalImageProtocol::Kitty;
        let (text, hits) = draw(&mut app, 80, 24)?;
        for word in [
            "슬라이드 1/1",
            "(제목 없음)",
            "제목을 입력하십시오",
            "부제목을 입력하십시오",
            "발표자 노트",
            "F5 재생",
            "F6 픽셀",
            "다크",
        ] {
            assert!(text.contains(word), "{word} missing from {text}");
        }
        for i in 0..2 {
            let rect = hits.find_rect(|h| *h == Placeholder(i)).unwrap();
            assert_eq!(hits.hit(rect.x, rect.y), Some(Placeholder(i)));
        }
        app.perform_action(ActionId::EditNotes);
        let (text, hits) = draw(&mut app, 80, 24)?;
        assert!(text.contains("[저장]") && hits.find_rect(|h| *h == NotesSave).is_some());
        app.cancel_inline_edit();
        app.perform_action(ActionId::ToggleFilesDrawer);
        app.right_drawer.as_mut().unwrap().file_hits = vec!["파일.pptx".into()];
        let (text, hits) = draw(&mut app, 80, 24)?;
        assert!(text.contains("파일.pptx") && hits.find_rect(|h| *h == ModalItem(0)).is_some());
        app.perform_action(ActionId::ToggleReviewDrawer);
        let (text, hits) = draw(&mut app, 120, 40)?;
        for label in ["댓글 입력…", "추가", "답글", "해결", "삭제"] {
            assert!(text.contains(label), "{text}")
        }
        assert_eq!(
            hits.entries()
                .iter()
                .filter(|(_, h)| matches!(h, ModalItem(_)))
                .count(),
            4
        );
        app.perform_action(ActionId::ToggleAuditDrawer);
        let (text, hits) = draw(&mut app, 80, 24)?;
        assert!(text.contains("발표자 노트가 없습니다"), "{text}");
        assert!(text.contains("[i]") || text.contains("[!]"));
        let row = hits.find_rect(|h| *h == ModalItem(0)).unwrap();
        assert_eq!(hits.hit(row.x, row.y), Some(ModalItem(0)));
        Ok(())
    }

    #[test]
    fn export_controls_and_input_modal_hit_order() -> anyhow::Result<()> {
        use super::super::export_dialog::{export_hit_id, ExportHit::*};
        let mut app = StudioApp::blank(false, true)?;
        app.perform_action(ActionId::ExportPng);
        if let EditMode::Export(state) = &mut app.ui.edit_mode {
            state.status_msg = Some("Path unavailable".into());
            app.draft = "dest.png".into();
            state.output_path.clone_from(&app.draft);
        }
        let (text, hits) = draw(&mut app, 80, 24)?;
        for label in [
            "PDF",
            "PNG",
            "Markdown",
            "Overwrite",
            "dest.png",
            "Path unavailable",
            "Export",
            "Cancel",
            "2-up",
            "300 DPI",
        ] {
            assert!(text.contains(label), "{label} missing from {text}");
        }
        for id in export_hit_id(Format(0))..=export_hit_id(Cancel) {
            let row = hits.find_rect(|h| *h == ModalItem(id)).unwrap();
            assert_eq!(hits.hit(row.x, row.y), Some(ModalItem(id)));
        }
        for mode in [EditMode::InsertLinkUrl, EditMode::InsertPicturePath] {
            app.ui.edit_mode = mode;
            let (_, hits) = draw(&mut app, 80, 24)?;
            let card = hits.find_rect(|h| *h == ModalCard).unwrap();
            assert_eq!(hits.hit(card.x, card.y), Some(ModalCard));
            let field = hits.find_rect(|h| *h == ModalInput).unwrap();
            assert_eq!(hits.hit(field.x, field.y), Some(ModalInput));
        }
        Ok(())
    }

    #[test]
    fn compact_help_offsets_keep_action_ids_and_korean_labels() -> anyhow::Result<()> {
        let mut app = StudioApp::blank(true, true)?;
        app.perform_action(ActionId::OpenHelp);
        app.prepare_layout(Rect::new(0, 0, 40, 12), (1, 2));
        let mut term = Terminal::new(TestBackend::new(40, 12))?;
        let mut hits = Hits::new();
        let actions: Vec<_> = actions::ACTIONS
            .iter()
            .filter(|a| !a.shortcut.is_empty())
            .collect();
        for (offset, target) in [(0, actions[0]), (usize::MAX, *actions.last().unwrap())] {
            term.draw(|f| draw_text_ui_scrolled(f, &app.frame_view(), &mut hits, offset))?;
            let hit = ModalItem(target.id as usize);
            let row = hits.find_rect(|h| *h == hit).unwrap();
            assert_eq!(hits.hit(row.x, row.y), Some(hit));
            let text: String = term
                .backend()
                .buffer()
                .content
                .iter()
                .map(|c| c.symbol())
                .collect();
            let compact = text.replace(' ', "");
            assert!(
                compact.contains(&target.label(true).replace(' ', ""))
                    && compact.contains("단축키")
            );
        }
        Ok(())
    }

    #[test]
    fn export_buttons_change_state_and_preserve_path_on_card_click() -> anyhow::Result<()> {
        use super::super::export_dialog::{export_hit_id, ExportHit::*};
        use ratatui::crossterm::event::{
            Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };
        let mut app = StudioApp::blank(true, true)?;
        app.perform_action(ActionId::ExportPdf);
        let area = Rect::new(0, 0, 80, 24);
        super::super::input::handle_event(&mut app, Event::Paste("경로".into()), area);
        let click = |app: &mut StudioApp, hit: StudioHit| -> anyhow::Result<()> {
            let (text, hits) = draw(app, 80, 24)?;
            assert!(text.contains("경로") && text.contains("덮어쓰기"));
            let r = hits.find_rect(|h| *h == hit).unwrap();
            app.hits = hits;
            super::super::input::handle_event(
                app,
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    row: r.y,
                    column: r.x,
                    modifiers: KeyModifiers::NONE,
                }),
                area,
            );
            Ok(())
        };
        click(&mut app, ModalCard)?;
        for id in [Format(1), Dpi(2), PdfLayout(3), Overwrite] {
            click(&mut app, ModalItem(export_hit_id(id)))?
        }
        let EditMode::Export(state) = &app.ui.edit_mode else {
            panic!("export dismissed")
        };
        assert_eq!(state.output_path, "경로");
        assert_eq!(state.format_idx, 1);
        assert_eq!(state.dpi, 300);
        assert_eq!(state.layout, crate::export::PdfLayout::Handout4);
        assert!(state.overwrite);
        click(&mut app, ModalItem(export_hit_id(Cancel)))?;
        assert!(matches!(app.ui.edit_mode, EditMode::Normal));
        Ok(())
    }

    #[test]
    fn text_ui_dogfood_regressions() -> anyhow::Result<()> {
        use super::super::export_dialog::{export_hit_id, ExportHit::PdfLayout};
        use crate::audit::SlideAudit;
        use bitefoundry_pptx::{CommentAnchor, PptxEdit};
        let mut app = StudioApp::blank(false, true)?;
        // 1. IME indicator toggles A -> 한.
        let (text, hits) = draw(&mut app, 120, 40)?;
        assert!(hits
            .find_rect(|h| *h == Action(ActionId::ToggleIme))
            .is_some());
        assert!(!text.contains(" 한 "));
        app.perform_action(ActionId::ToggleIme);
        assert!(draw(&mut app, 120, 40)?.0.contains(" 한 "));
        app.perform_action(ActionId::ToggleIme);

        // 2. InsertTableGrid in Text UI opens InsertTable dialog instead of empty grid popover.
        app.perform_action(ActionId::InsertTableGrid);
        assert!(matches!(app.ui.edit_mode, EditMode::Dialog(_)));
        assert!(app.ui.active_popover.is_none());
        app.cancel_inline_edit();

        // 3. Default inserted table with text has zero low_contrast audit findings.
        super::super::popovers::table_grid_insert(&mut app, 2, 2)?;
        let slide_id = app.ui.selected_slide_id;
        let table_id = app.ui.selected_shape_id.unwrap();
        let mut table = app
            .session
            .deck()
            .tables(slide_id)?
            .into_iter()
            .find(|(id, _)| *id == table_id)
            .unwrap()
            .1;
        table.rows[0].cells[0].text = super::super::text_body("Item", false);
        table.rows[1].cells[0].text = super::super::text_body("10", false);
        app.apply_deck_edits(
            &[PptxEdit::SetTable {
                slide_id,
                shape_id: Some(table_id),
                xfrm: None,
                table,
            }],
            None,
        )?;
        let report = SlideAudit::run(app.session.deck())?;
        assert!(
            !report.findings.iter().any(|f| f.check == "low_contrast"),
            "{:?}",
            report.findings
        );

        // 4. Inline edit renders [Done], updates title on F8 mid-edit, and commits cleanly.
        app.perform_action(ActionId::EditTitle);
        assert!(draw(&mut app, 120, 40)?.0.contains("Edit title"));
        app.perform_action(ActionId::ToggleLang);
        let (text, hits) = draw(&mut app, 120, 40)?;
        assert!(text.contains("제목 편집") && text.contains("[완료]"));
        assert!(hits.find_rect(|h| *h == NotesSave).is_some());
        app.perform_action(ActionId::ToggleLang);
        app.cancel_inline_edit();

        // 5. Review drawer separates Resolve/Delete and offers CommentEdit on comment headings.
        app.apply_deck_edits(
            &[PptxEdit::AddComment {
                slide_id,
                author: "Ada".into(),
                text: "Check".into(),
                anchor: CommentAnchor::Slide,
            }],
            None,
        )?;
        app.perform_action(ActionId::ToggleReviewDrawer);
        let (text, hits) = draw(&mut app, 120, 40)?;
        assert!(text.contains("Resolve Delete"), "{text}");
        assert!(hits.find_rect(|h| *h == CommentEdit(0)).is_some());

        // 6. Audit summary fits cleanly inside 120x40 docked drawer.
        app.perform_action(ActionId::ToggleAuditDrawer);
        let (text, _) = draw(&mut app, 120, 40)?;
        assert!(text.contains("info"), "{text}");
        app.right_drawer = None;

        // 7. Export modal shows 3-up between 2-up and 4-up while keeping PdfLayout(5).
        app.perform_action(ActionId::ExportPdf);
        let (_, hits) = draw(&mut app, 100, 30)?;
        let x = |i| {
            hits.find_rect(|h| *h == ModalItem(export_hit_id(PdfLayout(i))))
                .unwrap()
                .x
        };
        assert!(x(2) < x(5) && x(5) < x(3) && x(3) < x(4));
        app.cancel_inline_edit();

        // 8. --read-only badge is visible and blocks edits immediately.
        app.dirty = false;
        app.read_only = true;
        assert!(draw(&mut app, 120, 40)?.0.contains("READ-ONLY"));
        let slides_before = app.session.deck().slides().len();
        app.perform_action(ActionId::NewSlide);
        assert_eq!(app.session.deck().slides().len(), slides_before);
        assert!(!app.dirty);
        app.perform_action(ActionId::EditTitle);
        assert!(matches!(app.ui.edit_mode, EditMode::Normal));

        // 9. CLI help lists enum values and schema validation reports accepted enum values.
        use clap::CommandFactory;
        let mut cmd = crate::cli::Cli::command();
        let chart = cmd.find_subcommand_mut("chart").unwrap();
        let help = chart.render_long_help().to_string();
        assert!(help.contains("col | bar"), "{help}");
        assert!(cmd
            .find_subcommand("core-properties")
            .unwrap()
            .get_arguments()
            .any(|a| a.get_id() == "category"));
        let err = crate::api::execute(
            &crate::ops::PathScope::default(),
            "chart",
            &serde_json::json!({
                "path": "x.pptx",
                "action": "upsert",
                "slide_id": 256,
                "kind": "column",
                "series": []
            }),
            4000,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("expected one of:") && err.contains("col"),
            "{err}"
        );
        Ok(())
    }

    #[test]
    fn slide_card_without_a_scene_matches_the_scene() -> anyhow::Result<()> {
        let area = Rect::new(0, 0, 120, 40);
        for (session, new_slide) in [
            (DeckSession::open("tests/fixtures/deck_kr.pptx")?, false),
            (DeckSession::blank()?, true),
        ] {
            let mut app = StudioApp::new(session, true, true);
            if new_slide {
                app.perform_action(ActionId::NewSlide);
            }
            app.layout = StudioLayout::compute(area, &app.ui);
            let scene = app.ensure_scene(app.ui.selected_slide_id)?.clone();
            let view = app.frame_view();
            let card = |scene| {
                let (mut buf, mut hits) = (Buffer::empty(area), Hits::new());
                slide_card(&mut buf, &view, &mut hits, view.layout.canvas, scene);
                (buf, hits)
            };
            let (with, with_hits) = card(Some(&scene));
            let (without, without_hits) = card(None);
            assert_eq!(with_hits.entries(), without_hits.entries());
            assert_eq!(with, without);
            let guides = with_hits
                .entries()
                .iter()
                .filter(|(_, h)| matches!(h, Placeholder(_)));
            assert_eq!(guides.count(), scene.placeholder_guides.len());
            let shapes = with_hits
                .entries()
                .iter()
                .filter(|(_, h)| matches!(h, CanvasShape(_)));
            assert!(shapes.count() > 0 || new_slide);
        }
        Ok(())
    }
}
