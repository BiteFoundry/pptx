use super::{
    chrome::{columns, rows, Chrome},
    input::InputOutcome,
    ActionId, EditMode, ExportDialogState, StudioApp, StudioFrameView, StudioHit,
};
use crate::{
    export::{self, ExportOptions, PdfLayout},
    ops::{bad, Result},
};
use bitefoundry_pixel_ui::{
    DrawCtx,
    UiFontRole::{Primary, Secondary},
};
use bitefoundry_tui_chrome::{centered_modal_rect, Editor};
use bitefoundry_tui_mouse::HitMap;
use ratatui::{
    crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind},
    layout::Margin,
};

const FORMATS: [ActionId; 4] = [
    ActionId::ExportPdf,
    ActionId::ExportPng,
    ActionId::ExportMarkdown,
    ActionId::PrintDeck,
];
const LAYOUTS: [PdfLayout; 5] = [
    PdfLayout::Deck,
    PdfLayout::Notes,
    PdfLayout::Handout2,
    PdfLayout::Handout4,
    PdfLayout::Handout6,
];
const DPI: [u32; 3] = [96, 150, 300];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExportHit {
    Format(usize),
    PdfLayout(usize),
    Dpi(usize),
    Overwrite,
    Path,
    Submit,
    Cancel,
}

pub(super) const fn export_hit_id(hit: ExportHit) -> usize {
    let controls = FORMATS.len() + LAYOUTS.len() + DPI.len();
    match hit {
        ExportHit::Format(i) => i,
        ExportHit::PdfLayout(i) => FORMATS.len() + i,
        ExportHit::Dpi(i) => FORMATS.len() + LAYOUTS.len() + i,
        ExportHit::Overwrite => controls,
        ExportHit::Path => controls + 1,
        ExportHit::Submit => controls + 2,
        ExportHit::Cancel => controls + 3,
    }
}

const LAYOUT: usize = export_hit_id(ExportHit::PdfLayout(0));
const RESOLUTION: usize = export_hit_id(ExportHit::Dpi(0));
const OVERWRITE: usize = export_hit_id(ExportHit::Overwrite);
const PATH: usize = export_hit_id(ExportHit::Path);
const SUBMIT: usize = export_hit_id(ExportHit::Submit);
const CANCEL: usize = export_hit_id(ExportHit::Cancel);
const SAVE_PDF: usize = CANCEL + 1;

pub fn open(app: &mut StudioApp, action: ActionId) {
    let format_idx = FORMATS.iter().position(|&id| id == action).unwrap();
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

fn default_path(format: usize) -> &'static str {
    match FORMATS[format] {
        ActionId::ExportPng => "slides",
        ActionId::ExportMarkdown => "slides.md",
        _ => "slides.pdf",
    }
}

fn submit(app: &mut StudioApp, state: &ExportDialogState, save_pdf: bool) -> Result<String> {
    let options = ExportOptions {
        layout: state.layout,
        dpi: state.dpi,
        overwrite: state.overwrite,
        ..Default::default()
    };
    let deck = app.session.deck();
    let action = if save_pdf {
        ActionId::ExportPdf
    } else {
        FORMATS[state.format_idx]
    };
    if app.read_only {
        return Err(bad("Writes disabled by --read-only"));
    }
    if action == ActionId::PrintDeck {
        export::print_deck_pdf(deck, &options)?;
        return Ok(if app.ui.ko {
            "OS 인쇄 스풀러로 전송함"
        } else {
            "Sent to OS print spooler"
        }
        .into());
    }
    let output = if state.output_path.is_empty() {
        default_path(state.format_idx)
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
        _ => unreachable!(),
    }
    Ok(format!("{} · {output}", action.label(app.ui.ko)))
}

fn cycle_index<T: Copy + Eq>(values: &[T], current: T, back: bool) -> usize {
    let i = values.iter().position(|&v| v == current).unwrap();
    (i + if back { values.len() - 1 } else { 1 }) % values.len()
}

fn activate(app: &mut StudioApp, item: usize) -> InputOutcome {
    let EditMode::Export(state) = &mut app.ui.edit_mode else {
        return InputOutcome::Ignored;
    };
    state.status_msg = None;
    match item {
        0..LAYOUT => state.format_idx = item,
        LAYOUT..RESOLUTION => state.layout = LAYOUTS[item - LAYOUT],
        RESOLUTION..OVERWRITE => state.dpi = DPI[item - RESOLUTION],
        CANCEL => app.cancel_inline_edit(),
        OVERWRITE => state.overwrite = !state.overwrite,
        SUBMIT | SAVE_PDF => {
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
    use KeyCode::*;
    let EditMode::Export(state) = &mut app.ui.edit_mode else {
        return InputOutcome::Ignored;
    };
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let back =
        matches!(key.code, BackTab | Up | Left) || key.modifiers.contains(KeyModifiers::SHIFT);
    let item = match key.code {
        Esc => CANCEL,
        Tab | BackTab => (state.format_idx + if back { 3 } else { 1 }) % FORMATS.len(),
        Up | Down => export_hit_id(ExportHit::PdfLayout(cycle_index(
            &LAYOUTS,
            state.layout,
            back,
        ))),
        Left | Right if ctrl || app.draft.is_empty() => {
            export_hit_id(ExportHit::Dpi(cycle_index(&DPI, state.dpi, back)))
        }
        Char('o' | 'O') if ctrl => OVERWRITE,
        Char('s' | 'S') if ctrl && state.format_idx == 3 => SAVE_PDF,
        Enter => SUBMIT,
        _ => {
            app.editor.edit(&mut app.draft, key, false);
            state.output_path.clone_from(&app.draft);
            state.status_msg = None;
            return InputOutcome::Base;
        }
    };
    activate(app, item)
}

/// Route modal clicks and pasted paths before Studio's generic modal handler.
pub fn handle_event(app: &mut StudioApp, event: &Event) -> Option<InputOutcome> {
    let EditMode::Export(state) = &mut app.ui.edit_mode else {
        return None;
    };
    match event {
        Event::Paste(text) => {
            app.editor.paste(&mut app.draft, text, false);
            state.output_path.clone_from(&app.draft);
            state.status_msg = None;
        }
        Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
            match app.hits.hit(m.column, m.row)? {
                StudioHit::ModalItem(PATH) => {
                    let r = app.hits.find_rect(|h| *h == StudioHit::ModalItem(PATH))?;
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

pub fn paint(
    view: &StudioFrameView<'_>,
    state: &ExportDialogState,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) -> Option<(u16, u16)> {
    use StudioHit::ModalItem;
    let area = view.layout.top.union(view.layout.status);
    let p = view.palette;
    let ko = view.ui.ko;
    let mut bar = Chrome::new(view, area, ctx, hits);
    bar.register(area, StudioHit::ModalBackdrop);
    bar.ctx.surf.fill_rect(bar.px(area), [0, 0, 0, 105]);
    let card = centered_modal_rect(area, 72, 16);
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
    let w = header.width.saturating_sub(6);
    bar.label(
        columns(&mut header, w),
        if ko {
            "내보내기 및 인쇄"
        } else {
            "Export & Print"
        },
        p.ink,
        Primary,
    );
    bar.register(header, ModalItem(CANCEL));
    bar.center(header, "Esc", p.muted, Secondary);
    let mut formats = rows(&mut body, 2);
    for (i, label) in ["PDF", "PNG", "Markdown", if ko { "인쇄" } else { "Print" }]
        .iter()
        .enumerate()
    {
        let w = formats.width / (4 - i as u16);
        bar.button(
            columns(&mut formats, w),
            ModalItem(export_hit_id(ExportHit::Format(i))),
            label,
            i == state.format_idx,
        );
    }
    let labels = match state.layout {
        PdfLayout::Deck => ("Deck", "슬라이드"),
        PdfLayout::Notes => ("Notes", "발표자 노트"),
        PdfLayout::Handout2 => ("Handout 2-up", "유인물 2장"),
        PdfLayout::Handout4 => ("Handout 4-up", "유인물 4장"),
        PdfLayout::Handout6 => ("Handout 6-up", "유인물 6장"),
    };
    let layout = if ko { labels.1 } else { labels.0 };
    let mut controls = rows(&mut body, 2);
    let w = controls.width / 3;
    bar.button(
        columns(&mut controls, w),
        ModalItem(export_hit_id(ExportHit::PdfLayout(cycle_index(
            &LAYOUTS,
            state.layout,
            false,
        )))),
        &format!("↕ PDF · {layout}"),
        matches!(state.format_idx, 0 | 3),
    );
    bar.button(
        columns(&mut controls, w),
        ModalItem(export_hit_id(ExportHit::Dpi(cycle_index(
            &DPI, state.dpi, false,
        )))),
        &format!("↔ PNG · {} dpi", state.dpi),
        state.format_idx == 1,
    );
    let label = if ko { "덮어쓰기" } else { "Overwrite" };
    let status = if state.overwrite { "[x]" } else { "[ ]" };
    bar.button(
        controls,
        ModalItem(OVERWRITE),
        &format!("{status} {label}"),
        state.overwrite,
    );
    let path_label = match (state.format_idx, ko) {
        (1, true) => "PNG 폴더 또는 단일 파일",
        (1, false) => "PNG folder or single file",
        (3, true) => "PDF 저장 경로",
        (3, false) => "Save PDF path",
        (_, true) => "출력 경로",
        (_, false) => "Output path",
    };
    bar.label(rows(&mut body, 1), path_label, p.muted, Secondary);
    let field = rows(&mut body, 1);
    bar.ctx
        .surf
        .fill_rounded_rect(bar.px(field), 4., p.chrome_bg);
    let input = field.inner(Margin::new(1, 0));
    bar.register(input, ModalItem(PATH));
    if view.draft.is_empty() {
        bar.label(input, default_path(state.format_idx), p.muted, Secondary);
    }
    let mut editor = Editor::new(false);
    editor.caret = view.editor.caret;
    let cursor = bar
        .ctx
        .input_strip(&mut editor, view.draft, input, area, view.cell_px, true);
    let hint = if ko {
        "Tab 형식   ↑↓ 레이아웃   Ctrl+←→ DPI   Ctrl+O 덮어쓰기"
    } else {
        "Tab format   ↑↓ layout   Ctrl+←→ DPI   Ctrl+O overwrite"
    };
    bar.label(
        rows(&mut body, 2),
        state.status_msg.as_deref().unwrap_or(hint),
        if state.status_msg.is_some() {
            p.ink
        } else {
            p.muted
        },
        Secondary,
    );
    let mut actions = rows(&mut body, 2);
    if state.format_idx == 3 {
        let w = actions.width * 2 / 5;
        bar.button(
            columns(&mut actions, w),
            ModalItem(SAVE_PDF),
            if ko {
                "PDF 저장 · Ctrl+S"
            } else {
                "Save PDF · Ctrl+S"
            },
            false,
        );
    }
    bar.button(
        actions,
        ModalItem(SUBMIT),
        &format!("{}  ↵", title(state, ko)),
        true,
    );
    cursor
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
        (1, PdfLayout::Handout6, 300)
    );
    assert!(state.overwrite);
    activate(&mut app, export_hit_id(ExportHit::Cancel));
    assert!(matches!(app.ui.edit_mode, EditMode::Normal));
    Ok(())
}
