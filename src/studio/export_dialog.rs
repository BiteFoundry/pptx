use super::{
    chrome::{columns, rows, Chrome},
    input::InputOutcome,
    ActionId, EditMode, ExportDialogState, StudioApp, StudioFrameView, StudioHit,
};
use crate::{
    export::{self, ExportOptions, PaperSize, PdfLayout},
    ops::{bad, Result},
    render::{render_scene_to_surface, MediaCache, SlideScene},
};
use bitefoundry_pixel_ui::{
    DrawCtx,
    UiFontRole::{Primary, Secondary},
};
use bitefoundry_pptx::PptxDeck;
use bitefoundry_tui_chrome::centered_modal_rect;
use bitefoundry_tui_mouse::HitMap;
use cosmic_text::Attrs;
use ratatui::{
    crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind},
    layout::{Margin, Rect},
};
use std::cell::{Cell, RefCell};

const FORMATS: [ActionId; 6] = [
    ActionId::ExportPdf,
    ActionId::ExportPng,
    ActionId::ExportMarkdown,
    ActionId::PrintDeck,
    ActionId::ExportHtml,
    ActionId::ExportSvg,
];
const LAYOUTS: [PdfLayout; 6] = [
    Layout::Deck,
    Layout::Notes,
    Layout::Handout2,
    Layout::Handout4,
    Layout::Handout6,
    Layout::Handout3,
];
type Layout = PdfLayout;
const DPI: [u32; 3] = [96, 150, 300];
const PRINT: usize = 3;

/// (session_id, deck_epoch, media_epoch, font_gen, slide_id, width px, height px)
type PreviewKey = (u64, u64, u64, u64, u32, u32, u32);

thread_local! {
    /// The text field the dialog's editor buffer belongs to: slides or path.
    static RANGE_FOCUS: Cell<bool> = const { Cell::new(false) };
    /// The last slide preview, so typing in the dialog does not render it again.
    static PREVIEW: RefCell<Option<(PreviewKey, tiny_skia::Pixmap)>> = const { RefCell::new(None) };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExportHit {
    Format(usize),
    PdfLayout(usize),
    Dpi(usize),
    Overwrite,
    Path,
    Submit,
    Cancel,
    SkipHidden,
    Paper,
    Orientation,
    SlideRange,
    PrevPage,
    NextPage,
    FewerCopies,
    MoreCopies,
}

/// The text view lists the first four formats and five layouts, so ids
/// 0..=15 keep their places; later options number from 17, after SAVE_PDF.
pub(super) const fn export_hit_id(hit: ExportHit) -> usize {
    const MORE: usize = SAVE_PDF + 1;
    match hit {
        ExportHit::Format(i) if i < 4 => i,
        ExportHit::Format(i) => MORE + i - 4,
        ExportHit::PdfLayout(i) if i < 5 => 4 + i,
        ExportHit::PdfLayout(_) => MORE + 2,
        ExportHit::Dpi(i) => 9 + i,
        ExportHit::Overwrite => 12,
        ExportHit::Path => 13,
        ExportHit::Submit => 14,
        ExportHit::Cancel => 15,
        ExportHit::SkipHidden => MORE + 3,
        ExportHit::Paper => MORE + 4,
        ExportHit::Orientation => MORE + 5,
        ExportHit::SlideRange => MORE + 6,
        ExportHit::PrevPage => MORE + 7,
        ExportHit::NextPage => MORE + 8,
        ExportHit::FewerCopies => MORE + 9,
        ExportHit::MoreCopies => MORE + 10,
    }
}

const SAVE_PDF: usize = 16;

fn decode(id: usize) -> Option<ExportHit> {
    use ExportHit::*;
    let fixed = [
        Overwrite,
        Path,
        Submit,
        Cancel,
        SkipHidden,
        Paper,
        Orientation,
        SlideRange,
        PrevPage,
        NextPage,
        FewerCopies,
        MoreCopies,
    ];
    (0..FORMATS.len())
        .map(Format)
        .chain((0..LAYOUTS.len()).map(PdfLayout))
        .chain((0..DPI.len()).map(Dpi))
        .chain(fixed)
        .find(|h| export_hit_id(*h) == id)
}

const fn hit(h: ExportHit) -> StudioHit {
    StudioHit::ModalItem(export_hit_id(h))
}

pub fn open(app: &mut StudioApp, action: ActionId) {
    let format_idx = FORMATS.iter().position(|&id| id == action).unwrap();
    RANGE_FOCUS.set(false);
    app.begin_input(
        EditMode::Export(ExportDialogState {
            format_idx,
            ..Default::default()
        }),
        String::new(),
    );
}

pub fn title(state: &ExportDialogState, ko: bool) -> &'static str {
    if FORMATS[state.format_idx] == ActionId::PrintDeck {
        if ko {
            "OS 인쇄 스풀러로 전송"
        } else {
            "Send to OS Print Spooler"
        }
    } else {
        FORMATS[state.format_idx].label(ko)
    }
}

fn default_path(action: ActionId) -> &'static str {
    match action {
        ActionId::ExportPng => "slides",
        ActionId::ExportMarkdown => "slides.md",
        ActionId::ExportHtml => "slides.html",
        ActionId::ExportSvg => "slides-svg",
        _ => "slides.pdf",
    }
}

/// One-based slide numbers and ranges such as `1,3-5`, as slide IDs in
/// the order given. Blank means every slide.
pub fn parse_slide_range(deck: &PptxDeck, text: &str) -> Result<Option<Vec<u32>>> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let ids: Vec<u32> = deck.slides().iter().map(|s| s.slide_id).collect();
    let n = ids.len();
    let number = |s: &str| {
        s.trim()
            .parse::<usize>()
            .ok()
            .filter(|v| (1..=n).contains(v))
            .ok_or_else(|| bad(format!("Slide \"{}\" is not between 1 and {n}", s.trim())))
    };
    let mut out = vec![];
    for part in text.split(',').filter(|p| !p.trim().is_empty()) {
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        let (a, b) = (number(a)?, number(b)?);
        if a > b {
            return Err(bad(format!("Range \"{}\" runs backwards", part.trim())));
        }
        for id in &ids[a - 1..b] {
            if !out.contains(id) {
                out.push(*id);
            }
        }
    }
    if out.is_empty() {
        return Err(bad("Enter slide numbers such as 1,3-5"));
    }
    Ok(Some(out))
}

/// Export options from the dialog; an invalid slide range is an error.
pub fn export_options(deck: &PptxDeck, state: &ExportDialogState) -> Result<ExportOptions> {
    Ok(ExportOptions {
        layout: state.layout,
        dpi: state.dpi,
        overwrite: state.overwrite,
        slide_ids: parse_slide_range(deck, &state.slide_ids_text)?,
        skip_hidden: state.skip_hidden,
        paper_size: state.paper_size,
        landscape: state.landscape,
    })
}

fn slots(layout: PdfLayout) -> usize {
    match layout {
        Layout::Deck | Layout::Notes => 1,
        Layout::Handout2 => 2,
        Layout::Handout3 => 3,
        Layout::Handout4 => 4,
        Layout::Handout6 => 6,
    }
}

/// Slide numbers the export covers, and its page count.
fn pages(deck: &PptxDeck, state: &ExportDialogState) -> (Vec<usize>, usize) {
    let slides = deck.slides();
    let ids = parse_slide_range(deck, &state.slide_ids_text)
        .ok()
        .flatten();
    let chosen: Vec<usize> = match ids {
        Some(ids) => ids
            .iter()
            .filter_map(|id| slides.iter().position(|s| s.slide_id == *id))
            .collect(),
        None => (0..slides.len()).collect(),
    };
    let chosen: Vec<usize> = chosen
        .into_iter()
        .filter(|&i| !(state.skip_hidden && slides[i].hidden))
        .collect();
    let total = chosen.len().div_ceil(slots(state.layout)).max(1);
    (chosen, total)
}

fn submit(app: &mut StudioApp, state: &ExportDialogState, save_pdf: bool) -> Result<String> {
    if app.read_only {
        return Err(bad("Writes disabled by --read-only"));
    }
    let deck = app.session.deck();
    let options = export_options(deck, state)?;
    let action = if save_pdf {
        ActionId::ExportPdf
    } else {
        FORMATS[state.format_idx]
    };
    let ko = app.ui.ko;
    if action == ActionId::PrintDeck {
        // The spooler prints one copy per job.
        let copies = state.copies.clamp(1, 99);
        for _ in 0..copies {
            export::print_deck_pdf(deck, &options)?;
        }
        let sent = if ko {
            "OS 인쇄 스풀러로 전송함"
        } else {
            "Sent to OS print spooler"
        };
        return Ok(if copies > 1 {
            format!("{sent} × {copies}")
        } else {
            sent.into()
        });
    }
    let output = if state.output_path.is_empty() {
        default_path(action)
    } else {
        &state.output_path
    };
    let path = app.scope.resolve(output)?;
    app.session.check_export_path(&path)?;
    match action {
        ActionId::ExportPdf => {
            export::export_pdf(deck, &path, &options)?;
        }
        ActionId::ExportPng => {
            export::export_pngs(deck, &path, &options)?;
        }
        ActionId::ExportMarkdown => {
            export::export_markdown(deck, Some(&path), &options)?;
        }
        ActionId::ExportHtml => {
            export::export_html_deck(deck, &path, &options)?;
        }
        ActionId::ExportSvg => {
            export::export_svg_slides(deck, &path, &options)?;
        }
        _ => unreachable!(),
    }
    Ok(format!("{} · {output}", action.label(ko)))
}

fn cycle_index<T: Copy + Eq>(values: &[T], current: T, back: bool) -> usize {
    let i = values.iter().position(|&v| v == current).unwrap();
    (i + if back { values.len() - 1 } else { 1 }) % values.len()
}

/// Moves the editor between the slide range and the output path.
fn focus_range(app: &mut StudioApp, on: bool) {
    let EditMode::Export(state) = &app.ui.edit_mode else {
        return;
    };
    RANGE_FOCUS.set(on);
    app.draft = if on {
        state.slide_ids_text.clone()
    } else {
        state.output_path.clone()
    };
    app.editor.caret = app.draft.len();
}

fn activate(app: &mut StudioApp, item: usize) -> InputOutcome {
    use ExportHit::*;
    let hit = decode(item);
    match hit {
        Some(SlideRange) => focus_range(app, true),
        Some(Path) => focus_range(app, false),
        _ => {}
    }
    let deck = app.session.deck();
    let EditMode::Export(state) = &mut app.ui.edit_mode else {
        return InputOutcome::Ignored;
    };
    state.status_msg = None;
    match hit {
        Some(Format(i)) => state.format_idx = i,
        Some(PdfLayout(i)) => state.layout = LAYOUTS[i],
        Some(Dpi(i)) => state.dpi = DPI[i],
        Some(Overwrite) => state.overwrite = !state.overwrite,
        Some(SkipHidden) => state.skip_hidden = !state.skip_hidden,
        Some(Paper) => {
            state.paper_size = match state.paper_size {
                PaperSize::Letter => PaperSize::A4,
                PaperSize::A4 => PaperSize::Letter,
            }
        }
        Some(Orientation) => state.landscape = !state.landscape,
        Some(PrevPage) => state.preview_page = state.preview_page.saturating_sub(1),
        Some(NextPage) => {
            state.preview_page = (state.preview_page + 1).min(pages(deck, state).1 - 1)
        }
        Some(FewerCopies) => state.copies = state.copies.saturating_sub(1).max(1),
        Some(MoreCopies) => state.copies = (state.copies + 1).min(99),
        Some(SlideRange | Path) => {}
        Some(Cancel) => app.cancel_inline_edit(),
        Some(Submit) | None if matches!(hit, Some(Submit)) || item == SAVE_PDF => {
            let settings = state.clone();
            match submit(app, &settings, item == SAVE_PDF) {
                Ok(msg) => {
                    app.cancel_inline_edit();
                    app.toasts.success(msg);
                }
                Err(e) => {
                    if let EditMode::Export(state) = &mut app.ui.edit_mode {
                        state.status_msg = Some(e.to_string());
                        if app.text_ui {
                            app.toasts.error(e.to_string());
                        }
                    }
                }
            }
        }
        _ => return InputOutcome::Ignored,
    }
    InputOutcome::Base
}

pub fn key(app: &mut StudioApp, key: KeyEvent) -> InputOutcome {
    use ExportHit::*;
    use KeyCode::*;
    let EditMode::Export(state) = &mut app.ui.edit_mode else {
        return InputOutcome::Ignored;
    };
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let back =
        matches!(key.code, BackTab | Up | Left) || key.modifiers.contains(KeyModifiers::SHIFT);
    let preview = matches!(state.format_idx, 0 | PRINT);
    let item = match key.code {
        Esc => Cancel,
        F(8) => {
            app.perform_action(ActionId::ToggleLang);
            return InputOutcome::Base;
        }
        Tab | BackTab => {
            let n = FORMATS.len();
            Format((state.format_idx + if back { n - 1 } else { 1 }) % n)
        }
        Up | Down if ctrl => {
            if back {
                MoreCopies
            } else {
                FewerCopies
            }
        }
        Up | Down => PdfLayout(cycle_index(&LAYOUTS, state.layout, back)),
        Left | Right if ctrl || app.draft.is_empty() => Dpi(cycle_index(&DPI, state.dpi, back)),
        PageUp => PrevPage,
        PageDown => NextPage,
        Char('[') if preview && !RANGE_FOCUS.get() => PrevPage,
        Char(']') if preview && !RANGE_FOCUS.get() => NextPage,
        Char('o' | 'O') if ctrl => Overwrite,
        Char('k' | 'K') if ctrl => SkipHidden,
        Char('p' | 'P') if ctrl => Paper,
        Char('l' | 'L') if ctrl => Orientation,
        Char('r' | 'R') if ctrl => {
            if RANGE_FOCUS.get() {
                Path
            } else {
                SlideRange
            }
        }
        Char('s' | 'S') if ctrl && state.format_idx == PRINT => return activate(app, SAVE_PDF),
        Enter => Submit,
        _ => {
            app.editor.edit(&mut app.draft, key, true);
            if RANGE_FOCUS.get() {
                state.slide_ids_text.clone_from(&app.draft);
                state.preview_page = 0;
            } else {
                state.output_path.clone_from(&app.draft);
            }
            state.status_msg = None;
            return InputOutcome::Base;
        }
    };
    activate(app, export_hit_id(item))
}

/// Route modal clicks and pasted paths before Studio's generic modal handler.
pub fn handle_event(app: &mut StudioApp, event: &Event) -> Option<InputOutcome> {
    let EditMode::Export(state) = &mut app.ui.edit_mode else {
        return None;
    };
    match event {
        Event::Paste(text) => {
            app.editor.paste(&mut app.draft, text, false);
            if RANGE_FOCUS.get() {
                state.slide_ids_text.clone_from(&app.draft);
            } else {
                state.output_path.clone_from(&app.draft);
            }
            state.status_msg = None;
        }
        Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
            match app.hits.hit(m.column, m.row)? {
                h @ (StudioHit::ModalItem(_) | StudioHit::ModalInput)
                    if h == hit(ExportHit::Path)
                        || h == hit(ExportHit::SlideRange)
                        || h == StudioHit::ModalInput =>
                {
                    if h != StudioHit::ModalInput {
                        focus_range(app, h == hit(ExportHit::SlideRange));
                    }
                    let r = app.hits.find_rect(|x| *x == h)?;
                    app.editor.click(&app.draft, r, m.column, m.row, false);
                }
                StudioHit::ModalItem(i) => return Some(activate(app, i)),
                StudioHit::ModalBackdrop => app.cancel_inline_edit(),
                _ => return None,
            }
        }
        _ => return None,
    }
    Some(InputOutcome::Base)
}

const LAYOUT_NAMES: [(&str, &str); 6] = [
    ("Deck", "슬라이드"),
    ("Notes", "발표자 노트"),
    ("Handout 2-up", "유인물 2장"),
    ("Handout 4-up", "유인물 4장"),
    ("Handout 6-up", "유인물 6장"),
    ("Handout 3-up", "유인물 3장"),
];

pub fn paint(
    view: &StudioFrameView<'_>,
    state: &ExportDialogState,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) -> Option<(u16, u16)> {
    paint_with_media(view, state, &mut MediaCache::new(), ctx, hits)
}

/// [paint] decoding preview media through the Studio's `media` cache.
pub(super) fn paint_with_media(
    view: &StudioFrameView<'_>,
    state: &ExportDialogState,
    media: &mut MediaCache,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) -> Option<(u16, u16)> {
    use ExportHit::*;
    use StudioHit::ModalItem;
    let area = view.layout.top.union(view.layout.status);
    let p = view.palette;
    let ko = view.ui.ko;
    let t = |en: &'static str, kr: &'static str| if ko { kr } else { en };
    let mut bar = Chrome::new(view, area, ctx, hits);
    let preview = matches!(state.format_idx, 0 | PRINT) && area.width >= 104;
    let card = centered_modal_rect(area, if preview { 104 } else { 72 }, 19);
    bar.card(card, true);
    let mut body = card.inner(Margin::new(2, 1));
    if preview {
        let pane = Rect {
            x: body.right().saturating_sub(30),
            width: 30.min(body.width),
            ..body
        };
        body.width = body.width.saturating_sub(32);
        paint_preview(view, state, media, &mut bar, pane);
    }
    let mut header = rows(&mut body, 2);
    let w = header.width.saturating_sub(6);
    bar.label(
        columns(&mut header, w),
        t("Export & Print", "내보내기 및 인쇄"),
        p.ink,
        Primary,
    );
    bar.register(header, ModalItem(export_hit_id(Cancel)));
    bar.center(header, "Esc", p.muted, Secondary);
    let mut formats = rows(&mut body, 2);
    let names = ["PDF", "PNG", "Markdown", t("Print", "인쇄"), "HTML", "SVG"];
    for (i, label) in names.iter().enumerate() {
        let w = formats.width / (names.len() - i) as u16;
        bar.button(
            columns(&mut formats, w),
            hit(Format(i)),
            label,
            i == state.format_idx,
        );
    }
    let at = LAYOUTS.iter().position(|l| *l == state.layout).unwrap_or(0);
    let layout = if ko {
        LAYOUT_NAMES[at].1
    } else {
        LAYOUT_NAMES[at].0
    };
    let mut controls = rows(&mut body, 2);
    let w = controls.width / 3;
    bar.button(
        columns(&mut controls, w),
        hit(PdfLayout(cycle_index(&LAYOUTS, state.layout, false))),
        &format!("PDF · {layout}"),
        matches!(state.format_idx, 0 | PRINT),
    );
    bar.button(
        columns(&mut controls, w),
        hit(Dpi(cycle_index(&DPI, state.dpi, false))),
        &format!("↔ PNG · {} dpi", state.dpi),
        state.format_idx == 1,
    );
    let check = |on: bool| if on { "[x]" } else { "[ ]" };
    bar.button(
        controls,
        hit(Overwrite),
        &format!("{} {}", check(state.overwrite), t("Overwrite", "덮어쓰기")),
        state.overwrite,
    );
    let mut options = rows(&mut body, 2);
    let w = options.width / 3;
    bar.button(
        columns(&mut options, w),
        hit(SkipHidden),
        &format!(
            "{} {}",
            check(state.skip_hidden),
            t("Skip hidden", "숨긴 슬라이드 제외")
        ),
        state.skip_hidden,
    );
    if matches!(state.format_idx, 0 | PRINT) && state.layout != Layout::Deck {
        let paper = match state.paper_size {
            PaperSize::Letter => "Letter",
            PaperSize::A4 => "A4",
        };
        bar.button(columns(&mut options, w), hit(Paper), paper, false);
        let orientation = if state.landscape {
            t("Landscape", "가로")
        } else {
            t("Portrait", "세로")
        };
        bar.button(options, hit(Orientation), orientation, state.landscape);
    }
    let range_focus = RANGE_FOCUS.get();
    let mut cursor = None;
    for (label, value, id, focused, placeholder) in [
        (
            t("Slides", "슬라이드"),
            &state.slide_ids_text,
            SlideRange,
            range_focus,
            t("All · e.g. 1,3-5", "전체 · 예: 1,3-5"),
        ),
        (
            t("Path", "경로"),
            &state.output_path,
            Path,
            !range_focus,
            default_path(FORMATS[state.format_idx]),
        ),
    ] {
        let mut line = rows(&mut body, 1);
        bar.label(columns(&mut line, 10), label, p.muted, Secondary);
        if focused {
            cursor = bar.field(view, line, view.draft, view.editor.caret);
        } else {
            bar.button(line, hit(id), value, false);
        }
        if value.is_empty() && !(focused && !view.draft.is_empty()) {
            bar.label(
                line.inner(Margin::new(1, 0)),
                placeholder,
                p.muted,
                Secondary,
            );
        }
        rows(&mut body, 1);
    }
    let hint = t(
        "Tab format  ↑↓ layout  Ctrl+R slides  Ctrl+K hidden  PgUp/PgDn page",
        "Tab 형식  ↑↓ 레이아웃  Ctrl+R 슬라이드  Ctrl+K 숨김  PgUp/PgDn 쪽",
    );
    bar.label(
        rows(&mut body, 1),
        state.status_msg.as_deref().unwrap_or(hint),
        if state.status_msg.is_some() {
            p.ink
        } else {
            p.muted
        },
        Secondary,
    );
    let mut actions = rows(&mut body, 2);
    if state.format_idx == PRINT {
        let w = actions.width * 2 / 5;
        bar.button(
            columns(&mut actions, w),
            ModalItem(SAVE_PDF),
            t("Save PDF · Ctrl+S", "PDF 저장 · Ctrl+S"),
            false,
        );
    }
    bar.button(
        actions,
        hit(Submit),
        &format!("{}  ↵", title(state, ko)),
        true,
    );
    cursor
}

/// A miniature of the page `preview_page`, its number and, for printing, copies.
fn paint_preview(
    view: &StudioFrameView<'_>,
    state: &ExportDialogState,
    media: &mut MediaCache,
    bar: &mut Chrome<'_, '_>,
    mut pane: Rect,
) {
    use ExportHit::*;
    let p = view.palette;
    let ko = view.ui.ko;
    let (chosen, total) = pages(view.deck, state);
    let page = state.preview_page.min(total - 1);
    let mut nav = rows(&mut pane, 2);
    bar.button(columns(&mut nav, 5), hit(PrevPage), "‹", false);
    let next = Rect {
        x: nav.right().saturating_sub(5),
        width: 5.min(nav.width),
        ..nav
    };
    bar.button(next, hit(NextPage), "›", false);
    nav.width = nav.width.saturating_sub(5);
    let label = format!("{} {} / {total}", if ko { "쪽" } else { "Page" }, page + 1);
    bar.center(nav, &label, p.ink, Secondary);
    if state.format_idx == PRINT {
        let mut copies = Rect {
            y: pane.bottom().saturating_sub(2),
            height: 2.min(pane.height),
            ..pane
        };
        pane.height = pane.height.saturating_sub(2);
        bar.button(columns(&mut copies, 5), hit(FewerCopies), "−", false);
        let more = Rect {
            x: copies.right().saturating_sub(5),
            width: 5.min(copies.width),
            ..copies
        };
        bar.button(more, hit(MoreCopies), "+", false);
        copies.width = copies.width.saturating_sub(5);
        let label = format!("{} {}", if ko { "매수" } else { "Copies" }, state.copies);
        bar.center(copies, &label, p.ink, Secondary);
    }
    let [x, y, w, h] = bar.px(pane.inner(Margin::new(1, 1)));
    let deck_layout = state.layout == Layout::Deck;
    let (sw, sh) = if deck_layout {
        let size = &view.deck.summary().slide_size;
        (size.cx_emu.max(1) as f32, size.cy_emu.max(1) as f32)
    } else {
        let (a, b) = match state.paper_size {
            PaperSize::Letter => (612., 792.),
            PaperSize::A4 => (595.28, 841.89),
        };
        if state.landscape {
            (b, a)
        } else {
            (a, b)
        }
    };
    let scale = (w / sw).min(h / sh);
    let (pw, ph) = (sw * scale, sh * scale);
    let sheet = [x + (w - pw) / 2., y + (h - ph) / 2., pw, ph];
    bar.ctx.surf.fill_rect(sheet, [255, 255, 255, 255]);
    bar.ctx
        .surf
        .stroke_rounded_rect(sheet, 0., 1., p.border_strong);
    let slides = &chosen[(page * slots(state.layout)).min(chosen.len())..];
    if deck_layout {
        let id = slides
            .first()
            .and_then(|&i| view.deck.slides().get(i).map(|s| s.slide_id));
        let Some(id) = id else { return };
        let size = [pw, ph].map(|v| v.round().max(1.) as u32);
        let key = (
            view.session_id,
            view.deck_epoch,
            view.media_epoch,
            view.font_gen,
            id,
            size[0],
            size[1],
        );
        PREVIEW.with_borrow_mut(|cache| {
            if cache.as_ref().is_none_or(|(k, _)| *k != key) {
                *cache = None;
                let ctx = &mut *bar.ctx;
                let (Ok(scene), Some(mut pix)) = (
                    SlideScene::build(view.deck, id, ctx.fonts),
                    tiny_skia::Pixmap::new(size[0], size[1]),
                ) else {
                    return;
                };
                let mut surf =
                    bitefoundry_pixel_ui::PixelSurface::new(pix.data_mut(), size[0], size[1]);
                render_scene_to_surface(
                    &scene,
                    view.deck,
                    // Stage 3C: pass chrome::studio_media_key(view.session_id, view.media_epoch)
                    view.deck_epoch,
                    media,
                    ctx.fonts,
                    ctx.swash,
                    &mut surf,
                    [0., 0., pw, ph],
                );
                *cache = Some((key, pix));
            }
            if let Some((_, pix)) = cache.as_ref() {
                bar.ctx.surf.draw_pixmap(
                    pix.as_ref(),
                    tiny_skia::Transform::from_translate(sheet[0], sheet[1]),
                    tiny_skia::FilterQuality::Nearest,
                    1.,
                    None,
                );
            }
        });
        return;
    }
    let [sx, sy, sw, sh] = sheet;
    let pad = sw.min(sh) * 0.06;
    let (cols, rows_n, lined) = match (state.layout, state.landscape) {
        (Layout::Notes, _) => (1, 2, true),
        (Layout::Handout2, false) => (1, 2, false),
        (Layout::Handout2, true) => (2, 1, false),
        (Layout::Handout3, _) => (2, 3, true),
        (Layout::Handout4, _) => (2, 2, false),
        (Layout::Handout6, false) => (2, 3, false),
        _ => (3, 2, false),
    };
    let cell_w = (sw - pad * 2.) / cols as f32;
    let cell_h = (sh - pad * 2.) / rows_n as f32;
    let line = [200, 205, 214, 255];
    let size = (cell_h * 0.3).clamp(7., 14.);
    for slot in 0..slots(state.layout) {
        // Notes keep the slide on top; Handout 3 puts slides left of note lines.
        let (c, r) = match state.layout {
            Layout::Notes => (0, 0),
            Layout::Handout3 => (0, slot),
            _ => (slot % cols, slot / cols),
        };
        let cell = [
            sx + pad + c as f32 * cell_w,
            sy + pad + r as f32 * cell_h,
            cell_w,
            cell_h,
        ];
        let frame = [cell[0] + 3., cell[1] + 3., cell[2] - 6., cell[3] - 6.];
        bar.ctx.surf.fill_rect(frame, [233, 236, 241, 255]);
        bar.ctx.surf.stroke_rounded_rect(frame, 0., 1., line);
        if let Some(index) = slides.get(slot) {
            let text = (index + 1).to_string();
            bar.ctx.draw_text(&text, frame, size, p.muted, Attrs::new());
        }
        if lined {
            // Ruled lines beside a Handout 3 slide, or below the Notes slide.
            let area = match state.layout {
                Layout::Notes => [cell[0], cell[1] + cell_h, cell_w, cell_h],
                _ => [cell[0] + cell_w, cell[1], cell_w, cell_h],
            };
            let gap = (area[3] / 5.).max(3.);
            let mut ly = area[1] + gap;
            while ly < area[1] + area[3] - 2. {
                bar.ctx
                    .surf
                    .fill_rect([area[0] + 4., ly, area[2] - 8., 1.], line);
                ly += gap;
            }
        }
    }
}

#[test]
fn export_hits_select_individual_options() -> anyhow::Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    open(&mut app, ActionId::ExportPdf);
    for hit in [
        ExportHit::Format(1),
        ExportHit::PdfLayout(4),
        ExportHit::Dpi(2),
        ExportHit::Overwrite,
    ] {
        assert_eq!(activate(&mut app, export_hit_id(hit)), InputOutcome::Base);
    }
    let EditMode::Export(state) = &app.ui.edit_mode else {
        panic!("expected export dialog")
    };
    assert_eq!(
        (state.format_idx, state.layout, state.dpi),
        (1, Layout::Handout6, 300)
    );
    assert!(state.overwrite);
    activate(&mut app, export_hit_id(ExportHit::Cancel));
    assert!(matches!(app.ui.edit_mode, EditMode::Normal));
    Ok(())
}

#[test]
fn hit_ids_stay_unique_and_keep_the_text_view_range() {
    let mut ids = std::collections::BTreeSet::new();
    for id in 0..40 {
        if let Some(h) = decode(id) {
            assert!(ids.insert(export_hit_id(h)));
        }
    }
    assert_eq!(ids.len(), FORMATS.len() + LAYOUTS.len() + DPI.len() + 12);
    assert!(!ids.contains(&SAVE_PDF));
    assert_eq!(export_hit_id(ExportHit::PdfLayout(3)), 7);
    assert_eq!(export_hit_id(ExportHit::Cancel), 15);
    assert!(export_hit_id(ExportHit::PdfLayout(5)) > SAVE_PDF);
}

#[test]
fn preview_pages_follow_range_hidden_and_layout() -> anyhow::Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    for _ in 0..4 {
        app.perform_action(ActionId::NewSlide);
    }
    open(&mut app, ActionId::PrintDeck);
    let EditMode::Export(state) = &mut app.ui.edit_mode else {
        panic!()
    };
    state.layout = Layout::Handout3;
    state.slide_ids_text = "1,3-5".into();
    let (chosen, total) = pages(app.session.deck(), state);
    assert_eq!((chosen, total), (vec![0, 2, 3, 4], 2));
    for _ in 0..3 {
        activate(&mut app, export_hit_id(ExportHit::NextPage));
    }
    activate(&mut app, export_hit_id(ExportHit::MoreCopies));
    let EditMode::Export(state) = &app.ui.edit_mode else {
        panic!()
    };
    assert_eq!((state.preview_page, state.copies), (1, 2));
    // The pane paints for every layout and keeps its page and copy controls.
    for layout in LAYOUTS {
        if let EditMode::Export(state) = &mut app.ui.edit_mode {
            state.layout = layout;
        }
        app.render_pixel_rgba(Rect::new(0, 0, 140, 44), (8, 16))
            .unwrap();
        for h in [
            ExportHit::PrevPage,
            ExportHit::NextPage,
            ExportHit::MoreCopies,
        ] {
            assert!(
                app.hits.find_rect(|x| *x == hit(h)).is_some(),
                "{layout:?} {h:?}"
            );
        }
    }
    Ok(())
}
