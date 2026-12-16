//! Precision geometry in both workspaces and quick formatting on the pixel canvas.
use super::{
    canvas_edit::{self, apply, selection, transform},
    chrome::{self, Chrome, Slot},
    dialogs::{format_number, parse_hex, DialogField, DialogKind, DialogState},
    ActionId, EditMode, RibbonPopover, StudioApp, StudioFrameView, StudioHit,
};
use anyhow::{ensure, Context, Result};
use bitefoundry_pixel_ui::{DrawCtx, UiFontRole};
use bitefoundry_pptx::{
    ChartAxisKind, ChartAxisSpec, ChartDataLabelSpec, ChartEditPayload, ChartGrouping, ChartKind,
    ChartLegendSpec, ChartSeriesData, ChartSummary, ColorSpec, ColorTransform, CropRect, FillSpec,
    GraphicFrameKind, HyperlinkAction, MediaInput, MediaKind, PictureEffects, PptxDeck, PptxEdit,
    ShapeKind, ShapeNode, TextBody, Transform2D,
};
use bitefoundry_tui_mouse::HitMap;
use ratatui::crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::layout::{Margin, Rect};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

thread_local! {
    static SELECT_ALL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

const LABEL: &str = "X Y W H (pt) °";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransformDraft {
    pub x_pt: f64,
    pub y_pt: f64,
    pub w_pt: f64,
    pub h_pt: f64,
    pub rot_deg: f64,
}

impl From<&Transform2D> for TransformDraft {
    fn from(x: &Transform2D) -> Self {
        Self {
            x_pt: x.off_x as f64 / 12700.,
            y_pt: x.off_y as f64 / 12700.,
            w_pt: x.ext_cx as f64 / 12700.,
            h_pt: x.ext_cy as f64 / 12700.,
            rot_deg: x.rot_60k as f64 / 60000.,
        }
    }
}

impl std::str::FromStr for TransformDraft {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        let values = s
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|v| !v.is_empty())
            .map(str::parse::<f64>)
            .collect::<Result<Vec<_>, _>>()?;
        let [x_pt, y_pt, w_pt, h_pt, rot_deg] = values[..] else {
            anyhow::bail!("Enter X Y W H and rotation")
        };
        ensure!(
            values.iter().all(|x| x.is_finite()) && w_pt > 0. && h_pt > 0.,
            "Use finite coordinates and positive dimensions"
        );
        Ok(Self {
            x_pt,
            y_pt,
            w_pt,
            h_pt,
            rot_deg,
        })
    }
}

impl TransformDraft {
    pub(super) fn fields(&self) -> [String; 5] {
        [self.x_pt, self.y_pt, self.w_pt, self.h_pt, self.rot_deg].map(|v| format!("{v:.1}"))
    }

    fn edited(x: Transform2D, draft: &str) -> Result<Transform2D> {
        let old = Self::from(&x).fields();
        let fields = draft
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|v| !v.is_empty())
            .collect::<Vec<_>>();
        ensure!(fields.len() == 5, "Enter X Y W H and rotation");
        let mut result = x;
        for (i, field) in fields.iter().enumerate() {
            if *field == old[i] {
                continue;
            }
            let n = field.parse::<f64>()?;
            ensure!(
                n.is_finite() && (!matches!(i, 2 | 3) || n > 0.),
                "Use finite coordinates and positive dimensions"
            );
            let emu = (n * 12700.).round() as i64;
            match i {
                0 => result.off_x = emu,
                1 => result.off_y = emu,
                2 => result.ext_cx = emu.max(1),
                3 => result.ext_cy = emu.max(1),
                _ => result.rot_60k = ((n % 360.) * 60000.).round() as i32,
            }
        }
        Ok(result)
    }

    pub fn apply(self, mut x: Transform2D) -> Transform2D {
        x.off_x = (self.x_pt * 12700.).round() as i64;
        x.off_y = (self.y_pt * 12700.).round() as i64;
        x.ext_cx = (self.w_pt * 12700.).round().max(1.) as i64;
        x.ext_cy = (self.h_pt * 12700.).round().max(1.) as i64;
        x.rot_60k = ((self.rot_deg % 360.) * 60000.).round() as i32;
        x
    }
}

fn selected(app: &StudioApp) -> Result<ShapeNode> {
    let id = app.ui.selected_shape_id.context("Select a shape")?;
    super::selected_shape(app.session.deck().shapes(app.ui.selected_slide_id)?, id)
        .context("Missing shape")
}

pub(super) fn open(app: &mut StudioApp) -> Result<()> {
    let s = selected(app)?;
    let d = TransformDraft::from(&transform(&s).context("Missing shape bounds")?);
    let draft = d.fields().join(" ");
    SELECT_ALL.set(false);
    app.begin_input(
        EditMode::InlineText {
            shape_id: Some(s.id),
            is_notes: false,
            label: LABEL.into(),
        },
        draft,
    );
    app.editor.hangul = false;
    Ok(())
}

pub(super) fn active(view: &StudioFrameView<'_>) -> bool {
    matches!(&view.ui.edit_mode,EditMode::InlineText{label,..} if label==LABEL)
}

fn submit(app: &mut StudioApp, style: Option<usize>) -> Result<()> {
    let slide_id = app.ui.selected_slide_id;
    let ids = selection(app);
    let mut shape = selected(app)?;
    let x = transform(&shape).context("Missing shape bounds")?;
    let xfrm = if style.is_none() {
        TransformDraft::edited(x, &app.draft)?
    } else {
        x
    };
    let mut edits = vec![];
    if let (Some(i), ShapeKind::Shape { fill, line, .. }) = (style, &mut shape.kind) {
        if i == 0 {
            *fill = if *fill == FillSpec::None {
                super::accent()
            } else {
                FillSpec::None
            };
        } else {
            let line = line.get_or_insert_with(Default::default);
            line.fill = if matches!(line.fill, FillSpec::None | FillSpec::Inherit) {
                super::accent()
            } else {
                FillSpec::None
            };
        }
        edits.push(PptxEdit::UpdateShape {
            slide_id,
            shape: Box::new(shape.clone()),
        });
    }
    if x != xfrm {
        edits.push(PptxEdit::MoveResizeRotateShape {
            slide_id,
            shape_id: shape.id,
            xfrm,
        });
    }
    apply(app, &edits, ids)?;
    if style.is_none() {
        app.cancel_inline_edit();
    }
    Ok(())
}

fn replace_selection(app: &mut StudioApp) {
    if SELECT_ALL.replace(false) {
        app.draft.clear();
        app.editor.caret = 0;
    }
}

pub(super) fn handle(app: &mut StudioApp, event: &Event) -> Result<bool> {
    match event {
        Event::Key(k) => match k.code {
            KeyCode::Esc => app.cancel_inline_edit(),
            KeyCode::Enter => submit(app, None)?,
            KeyCode::Char('a' | 'A') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                SELECT_ALL.set(true);
            }
            _ => {
                if matches!(
                    k.code,
                    KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Delete
                ) && !k
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                {
                    replace_selection(app);
                } else {
                    SELECT_ALL.set(false);
                }
                app.editor.edit(&mut app.draft, *k, false);
            }
        },
        Event::Paste(text) => {
            replace_selection(app);
            app.editor.paste(&mut app.draft, text, false);
        }
        Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
            match app.hits.hit(m.column, m.row) {
                Some(StudioHit::ModalItem(i)) => submit(app, Some(i))?,
                Some(StudioHit::Action(a @ (ActionId::BringToFront | ActionId::SendToBack))) => {
                    super::canvas_edit::perform_action(app, a)?;
                }
                _ => {
                    app.cancel_inline_edit();
                    return Ok(false);
                }
            }
        }
        _ => {}
    }
    Ok(true)
}

struct StyleMenu {
    fill: bool,
    line: bool,
}

impl StyleMenu {
    fn paint(&self, bar: &mut Chrome<'_, '_>, ko: bool) {
        let p = bar.ctx.palette;
        bar.ctx.surf.clear(p.surface_elevated);
        let mut row = bar.area;
        let w = row.width / 4;
        for (i, (en, kr, on)) in [("Fill", "채우기", self.fill), ("Line", "윤곽선", self.line)]
            .into_iter()
            .enumerate()
        {
            bar.button(
                chrome::columns(&mut row, w),
                StudioHit::ModalItem(i),
                if ko { kr } else { en },
                on,
            );
        }
        for a in [ActionId::BringToFront, ActionId::SendToBack] {
            bar.button(
                chrome::columns(&mut row, w),
                StudioHit::Action(a),
                a.label(ko),
                false,
            );
        }
    }
}

pub(super) fn paint(view: &StudioFrameView<'_>, slot: &mut Slot<'_, '_>) -> Option<(u16, u16)> {
    let mut area = slot.area;
    let mut strip = chrome::rows(&mut area, 2);
    let mut cursor = None;
    slot.tile(view, strip, |bar| {
        let p = bar.ctx.palette;
        bar.ctx.surf.clear(p.surface_elevated);
        let width = 18.min(strip.width / 3);
        bar.center(
            chrome::columns(&mut strip, width),
            LABEL,
            p.accent,
            bitefoundry_pixel_ui::UiFontRole::Secondary,
        );
        bar.ctx
            .surf
            .fill_rounded_rect(bar.px(strip), 5., p.chrome_bg);
        let field = strip.inner(ratatui::layout::Margin::new(1, 0));
        let mut editor = bitefoundry_tui_chrome::Editor::new(false);
        editor.caret = view.editor.caret;
        cursor = bar
            .ctx
            .input_strip(&mut editor, view.draft, field, bar.area, view.cell_px, true);
        if let Some((x, y)) = cursor {
            let [l, t, _, h] = bar.px(ratatui::layout::Rect::new(x, y, 1, strip.height));
            bar.ctx.surf.fill_rect([l, t + 3., 2., h - 6.], p.accent);
        }
        if SELECT_ALL.get() {
            bar.ctx.surf.fill_rect(bar.px(field), [54, 140, 255, 72]);
        }
    });
    let row = chrome::rows(&mut area, 2);
    let id = view.ui.selected_shape_id?;
    if let Some(ShapeNode {
        kind: ShapeKind::Shape { fill, line, .. },
        ..
    }) = super::canvas_edit::view_shape(view, id)
    {
        let menu = StyleMenu {
            fill: !matches!(fill, FillSpec::None | FillSpec::Inherit),
            line: line.is_some_and(|l| !matches!(l.fill, FillSpec::None | FillSpec::Inherit)),
        };
        slot.tile(view, row, |bar| menu.paint(bar, view.ui.ko));
    }
    cursor
}

// ---------------------------------------------------------------------------
// Structured dialogs: open by action, apply by kind.

const PICTURE_EXTS: [&str; 11] = [
    "png", "jpg", "jpeg", "gif", "bmp", "webp", "tif", "tiff", "svg", "emf", "wmf",
];
const PATTERNS: [&str; 12] = [
    "pct20",
    "ltHorz",
    "ltVert",
    "dkDnDiag",
    "dkUpDiag",
    "smGrid",
    "smCheck",
    "diagCross",
    "weave",
    "plaid",
    "sphere",
    "trellis",
];
const PICTURE_LIMIT: u64 = 64 * 1024 * 1024;
const MARKDOWN_LIMIT: u64 = 16 * 1024 * 1024;
/// Largest box a new picture gets, in points, before the slide's own limit.
const PICTURE_BOX_PT: (f64, f64) = (480., 320.);

fn tr(ko: bool, en: &'static str, kr: &'static str) -> &'static str {
    if ko {
        kr
    } else {
        en
    }
}

fn srgb(rgb: [u8; 3]) -> ColorSpec {
    ColorSpec::Srgb(rgb, vec![])
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .with_context(|| format!("Cannot open {}", path.display()))?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "{} exceeds {} MiB",
        path.display(),
        limit >> 20
    );
    Ok(bytes)
}

/// The file chosen in a picker field, resolved inside the session's path scope.
pub(super) fn picked(app: &StudioApp, state: &DialogState, id: &str) -> Result<Option<PathBuf>> {
    state
        .file_path(id)
        .map(|p| Ok(app.scope.resolve(&p.to_string_lossy())?))
        .transpose()
}

fn slide(app: &StudioApp) -> Result<u32> {
    app.current_slide_id().context("No slide selected")
}

/// Open the structured dialog for `action`. Forms the core builds itself
/// (document properties, sanitize, slide size, header and footer, size and
/// position) come from `StudioApp::build_dialog`; HTML and SVG export open the
/// export dialog.
pub fn open_dialog(app: &mut StudioApp, action: ActionId) -> Result<()> {
    use ActionId::*;
    let state = match action {
        ExportHtml | ExportSvg => {
            ensure!(!app.read_only, "writes disabled by --read-only");
            super::export_dialog::open(app, action);
            return Ok(());
        }
        DocProperties | SanitizeDeck | SlideSize | HeaderFooter | EditSizePos => {
            app.build_dialog(action)?
        }
        InsertTable | InsertTableGrid => table_dialog(app.ui.ko),
        InsertChart | EditChartData => chart_dialog(app, action == EditChartData)?,
        InsertPicture | ReplacePicture | CropPicture => picture_dialog(app, action)?,
        InsertHyperlink => hyperlink_dialog(app)?,
        FormatBackground => background_dialog(app.ui.ko),
        FillTemplate => template_dialog(app),
        ImportMarkdown => markdown_dialog(app),
        _ => anyhow::bail!("No dialog for {action:?}"),
    };
    app.open_dialog(state);
    Ok(())
}

/// Apply a dialog the core does not handle itself. `secondary` is the
/// dialog's second button: "Apply to all" for backgrounds, "Remove link" for
/// hyperlinks.
pub fn apply_dialog(app: &mut StudioApp, state: DialogState, secondary: bool) -> Result<()> {
    match state.kind {
        DialogKind::InsertTable => {
            let n = |id: &str, max: f64| state.number(id).unwrap_or(1.).clamp(1., max) as usize;
            let style = state
                .selected("style")
                .checked_sub(1)
                .and_then(|i| table_style_presets().get(i))
                .map(|s| s.0);
            let options = (state.checked("header"), state.checked("banded"), style);
            insert_table_with(app, (n("rows", 20.), n("cols", 12.)), options)
        }
        DialogKind::ChartEditor => apply_chart(app, &state),
        DialogKind::PictureDialog => apply_picture(app, &state),
        DialogKind::HyperlinkEditor => apply_hyperlink(app, &state, secondary),
        DialogKind::FormatBackground => apply_background(app, &state, secondary),
        DialogKind::FillTemplate => apply_template(app, &state),
        DialogKind::ImportMarkdown => apply_markdown(app, &state),
        DialogKind::Custom("insert_media") => apply_media(app, &state),
        _ => anyhow::bail!("{} is not available yet", state.title),
    }
}

/// Apply `edits` to `shape_id` as one undo step and keep it selected.
fn edit_kept(
    app: &mut StudioApp,
    edits: &[PptxEdit],
    action: ActionId,
    shape_id: u32,
) -> Result<()> {
    if app.apply_labeled_edits(edits, Some(action.label(app.ui.ko)), None)? {
        canvas_edit::select(app, [shape_id]);
    }
    Ok(())
}

fn add_and_select(
    app: &mut StudioApp,
    slide_id: u32,
    edits: &[PptxEdit],
    action: ActionId,
) -> Result<()> {
    if app.apply_labeled_edits(edits, Some(action.label(app.ui.ko)), None)? {
        let deck = app.session.deck();
        let id = deck
            .shapes(slide_id)?
            .last()
            .context("Missing inserted shape")?
            .id;
        canvas_edit::select(app, [id]);
    }
    Ok(())
}

// --- Tables

fn table_dialog(ko: bool) -> DialogState {
    let t = |en, kr| tr(ko, en, kr);
    let styles: Vec<&str> = std::iter::once(t("Default", "기본"))
        .chain(table_style_presets().iter().map(|s| s.1))
        .collect();
    let mut d = DialogState::new(
        DialogKind::InsertTable,
        ko,
        ActionId::InsertTable.label(ko),
        vec![
            DialogField::number("rows", t("Rows", "행"), 3., (Some(1.), Some(20.)), 1., ""),
            DialogField::number(
                "cols",
                t("Columns", "열"),
                4.,
                (Some(1.), Some(12.)),
                1.,
                "",
            ),
            DialogField::checkbox("header", t("Header row", "머리글 행"), true),
            DialogField::checkbox("banded", t("Banded rows", "줄무늬 행"), true),
            DialogField::select("style", t("Style", "스타일"), &styles, 0),
        ],
    );
    d.confirm_label = t("Insert", "삽입").into();
    d
}

/// Insert a `rows` x `cols` table, as the table grid popover does on a click.
pub fn table_grid_insert(app: &mut StudioApp, rows: usize, cols: usize) -> Result<()> {
    insert_table_with(app, (rows, cols), (true, false, None))
}

fn insert_table_with(
    app: &mut StudioApp,
    size: (usize, usize),
    (header, banded, style): (bool, bool, Option<&str>),
) -> Result<()> {
    ensure!(
        (1..=20).contains(&size.0) && (1..=12).contains(&size.1),
        "A table has 1 to 20 rows and 1 to 12 columns"
    );
    let slide_id = slide(app)?;
    let deck = app.session.deck();
    let slide_size = &deck.summary().slide_size;
    let bounds = super::placement(slide_size, ActionId::InsertTable);
    let shapes = deck.shapes(slide_id)?;
    let xfrm = canvas_edit::free_placement(&shapes, slide_size, bounds.ext_cx, bounds.ext_cy);
    let mut edit = super::insert_table(slide_id, xfrm, size);
    if let PptxEdit::SetTable { table, .. } = &mut edit {
        table.first_row = header;
        table.band_row = banded;
        if let Some(id) = style {
            table.style_id = Some(id.into());
            // Explicit cell fills would hide the style's colors.
            for cell in table.rows.iter_mut().flat_map(|r| &mut r.cells) {
                cell.fill = FillSpec::Inherit;
            }
        }
    }
    add_and_select(app, slide_id, &[edit], ActionId::InsertTable)
}

// --- Charts

const CHART_KINDS: [(ChartKind, &str, &str); 17] = [
    (ChartKind::Col, "Column", "세로 막대형"),
    (ChartKind::Bar, "Bar", "가로 막대형"),
    (ChartKind::Line, "Line", "꺾은선형"),
    (ChartKind::Area, "Area", "영역형"),
    (ChartKind::Pie, "Pie", "원형"),
    (ChartKind::Doughnut, "Doughnut", "도넛형"),
    (ChartKind::Scatter, "Scatter", "분산형"),
    (ChartKind::Bubble, "Bubble", "거품형"),
    (ChartKind::Radar, "Radar", "방사형"),
    (ChartKind::Waterfall, "Waterfall", "폭포"),
    (ChartKind::Treemap, "Treemap", "트리맵"),
    (ChartKind::Funnel, "Funnel", "깔때기형"),
    (ChartKind::Sunburst, "Sunburst", "선버스트"),
    (ChartKind::Histogram, "Histogram", "히스토그램"),
    (ChartKind::BoxWhisker, "Box and whisker", "상자 수염"),
    (ChartKind::Stock, "Stock", "주식형"),
    (ChartKind::OfPie, "Pie of pie", "원형 대 원형"),
];
const GROUPINGS: [(ChartGrouping, &str, &str); 4] = [
    (ChartGrouping::Clustered, "Clustered", "묶은"),
    (ChartGrouping::Stacked, "Stacked", "누적"),
    (
        ChartGrouping::PercentStacked,
        "100% stacked",
        "100% 기준 누적",
    ),
    (ChartGrouping::Standard, "Standard", "표준"),
];
const LEGENDS: [(&str, &str, &str); 5] = [
    ("", "None", "없음"),
    ("r", "Right", "오른쪽"),
    ("b", "Bottom", "아래쪽"),
    ("t", "Top", "위쪽"),
    ("l", "Left", "왼쪽"),
];

fn labels_of<T>(list: &[(T, &'static str, &'static str)], ko: bool) -> Vec<&'static str> {
    list.iter().map(|l| tr(ko, l.1, l.2)).collect()
}

fn xy(kind: ChartKind) -> bool {
    matches!(kind, ChartKind::Scatter | ChartKind::Bubble)
}

fn selected_chart(app: &StudioApp) -> Result<(u32, ChartSummary)> {
    let slide_id = slide(app)?;
    let id = app.ui.selected_shape_id.context("Select a chart first")?;
    let chart = app
        .session
        .deck()
        .charts(slide_id)?
        .into_iter()
        .find(|c| c.shape_id == id)
        .context("Select a chart first")?;
    Ok((slide_id, chart))
}

/// Grid of a chart: categories (or X) first, then one column per series and,
/// for bubbles, a size column after each series.
fn chart_grid(c: &ChartSummary, ko: bool) -> (Vec<String>, Vec<Vec<String>>) {
    let cell =
        |v: Option<&Option<f64>>| v.copied().flatten().map(format_number).unwrap_or_default();
    let first = c.series.first();
    let n = c
        .series
        .iter()
        .map(|s| s.values.len().max(s.categories.len()))
        .max()
        .unwrap_or(0);
    let mut headers = vec![if xy(c.kind) {
        "X"
    } else {
        tr(ko, "Category", "항목")
    }
    .to_owned()];
    let mut rows: Vec<Vec<String>> = (0..n)
        .map(|i| {
            vec![match first {
                Some(s) if xy(c.kind) => cell(s.x_values.get(i)),
                Some(s) => s.categories.get(i).cloned().unwrap_or_default(),
                None => String::new(),
            }]
        })
        .collect();
    for s in &c.series {
        headers.push(s.name.clone());
        for (i, row) in rows.iter_mut().enumerate() {
            row.push(cell(s.values.get(i)));
        }
        if c.kind == ChartKind::Bubble {
            headers.push(format!("{} ({})", s.name, tr(ko, "size", "크기")));
            for (i, row) in rows.iter_mut().enumerate() {
                row.push(cell(s.bubble_sizes.get(i)));
            }
        }
    }
    (headers, rows)
}

fn is_x_axis(a: &ChartAxisSpec, xy: bool) -> bool {
    matches!(a.kind, ChartAxisKind::Category | ChartAxisKind::Date)
        || (xy && matches!(a.kind, ChartAxisKind::Value) && a.position.as_deref() == Some("b"))
}

/// The X and Y axes of a chart, in that order.
fn chart_axes(axes: &[ChartAxisSpec], kind: ChartKind) -> [Option<&ChartAxisSpec>; 2] {
    let live = || axes.iter().filter(|a| !a.delete);
    [
        live().find(|a| is_x_axis(a, xy(kind))),
        live().find(|a| matches!(a.kind, ChartAxisKind::Value) && !is_x_axis(a, xy(kind))),
    ]
}

fn chart_dialog(app: &StudioApp, edit: bool) -> Result<DialogState> {
    let ko = app.ui.ko;
    let t = |en, kr| tr(ko, en, kr);
    let old = if edit {
        Some(selected_chart(app)?.1)
    } else {
        None
    };
    let (kind, headers, rows) = match &old {
        Some(c) => {
            let (h, r) = chart_grid(c, ko);
            (c.kind, h, r)
        }
        None => (
            ChartKind::Col,
            [
                t("Category", "항목"),
                t("Sales", "매출"),
                t("Costs", "비용"),
            ]
            .map(String::from)
            .into(),
            [("Q1", 3, 2), ("Q2", 5, 3), ("Q3", 4, 3), ("Q4", 7, 4)]
                .map(|(q, a, b)| vec![q.into(), a.to_string(), b.to_string()])
                .into(),
        ),
    };
    let pick = |i: Option<usize>| i.unwrap_or(0);
    let kind_at = pick(CHART_KINDS.iter().position(|k| k.0 == kind));
    let grouping = old.as_ref().and_then(|c| c.grouping);
    let grouping = pick(GROUPINGS.iter().position(|g| Some(g.0) == grouping));
    let legend = match old.as_ref().map(|c| c.legend.as_ref()) {
        Some(None) => 0,
        Some(Some(l)) if l.delete => 0,
        Some(Some(l)) => pick(
            LEGENDS
                .iter()
                .position(|x| Some(x.0) == l.position.as_deref()),
        )
        .max(1),
        None => 1,
    };
    let labels = old
        .as_ref()
        .and_then(|c| c.data_labels.as_ref())
        .is_some_and(|d| !d.delete && d.show_value);
    let colors = old
        .as_ref()
        .map(|c| {
            let hex = |s: &ChartSeriesData| match &s.color {
                Some(ColorSpec::Srgb([r, g, b], _)) => format!("#{r:02X}{g:02X}{b:02X}"),
                _ => String::new(),
            };
            c.series.iter().map(hex).collect::<Vec<_>>().join(", ")
        })
        .unwrap_or_default();
    let axis = |i: usize| {
        old.as_ref()
            .and_then(|c| chart_axes(&c.axes, c.kind)[i].and_then(|a| a.title.clone()))
            .unwrap_or_default()
    };
    let kinds = labels_of(&CHART_KINDS, ko);
    let groupings = labels_of(&GROUPINGS, ko);
    let legends = labels_of(&LEGENDS, ko);
    let action = if edit {
        ActionId::EditChartData
    } else {
        ActionId::InsertChart
    };
    let mut d = DialogState::new(
        DialogKind::ChartEditor,
        ko,
        action.label(ko),
        vec![
            DialogField::select("kind", t("Chart type", "차트 종류"), &kinds, kind_at),
            DialogField::select("grouping", t("Grouping", "그룹화"), &groupings, grouping),
            DialogField::text(
                "title",
                t("Title", "제목"),
                old.as_ref()
                    .and_then(|c| c.title.clone())
                    .unwrap_or_default(),
            ),
            DialogField::select("legend", t("Legend", "범례"), &legends, legend),
            DialogField::checkbox("labels", t("Data labels", "데이터 레이블"), labels),
            DialogField::text("colors", t("Series colors", "계열 색"), colors)
                .placeholder("#4472C4, #ED7D31"),
            DialogField::text("x_title", t("X axis title", "X축 제목"), axis(0)),
            DialogField::text("y_title", t("Y axis title", "Y축 제목"), axis(1)),
            DialogField::grid("data", t("Data", "데이터"), headers, rows),
        ],
    );
    d.target_id = old.map(|c| c.shape_id);
    d.confirm_label = if edit {
        t("Apply", "적용")
    } else {
        t("Insert", "삽입")
    }
    .into();
    Ok(d)
}

fn chart_series(state: &DialogState, kind: ChartKind) -> Result<Vec<ChartSeriesData>> {
    let (headers, rows) = state.grid("data").context("Missing data grid")?;
    let rows: Vec<&Vec<String>> = rows
        .iter()
        .filter(|r| r.iter().any(|c| !c.trim().is_empty()))
        .collect();
    ensure!(
        !rows.is_empty() && headers.len() > 1,
        "Enter at least one series with values"
    );
    let num = |s: &str| -> Result<Option<f64>> {
        let s = s.trim();
        if s.is_empty() {
            return Ok(None);
        }
        let v = s.parse::<f64>().ok().filter(|v| v.is_finite());
        v.map(Some)
            .with_context(|| format!("\"{s}\" is not a number"))
    };
    let column = |c: usize| rows.iter().map(|r| num(&r[c])).collect::<Result<Vec<_>>>();
    let (categories, x_values) = if xy(kind) {
        (vec![], column(0)?)
    } else {
        (
            rows.iter().map(|r| r[0].trim().to_owned()).collect(),
            vec![],
        )
    };
    let bubble = kind == ChartKind::Bubble;
    (1..headers.len())
        .step_by(if bubble { 2 } else { 1 })
        .enumerate()
        .map(|(i, c)| {
            let name = headers[c].trim();
            Ok(ChartSeriesData {
                name: if name.is_empty() {
                    format!("Series {}", i + 1)
                } else {
                    name.to_owned()
                },
                categories: categories.clone(),
                values: column(c)?,
                x_values: x_values.clone(),
                bubble_sizes: match (bubble, c + 1 < headers.len()) {
                    (true, true) => column(c + 1)?,
                    (true, false) => vec![Some(1.); rows.len()],
                    _ => vec![],
                },
                ..Default::default()
            })
        })
        .collect()
}

fn grouping_for(kind: ChartKind, g: ChartGrouping) -> Option<ChartGrouping> {
    match kind {
        ChartKind::Col | ChartKind::Bar => Some(g),
        ChartKind::Line | ChartKind::Area if g == ChartGrouping::Clustered => {
            Some(ChartGrouping::Standard)
        }
        ChartKind::Line | ChartKind::Area => Some(g),
        _ => None,
    }
}

fn titled_axes(axes: &[ChartAxisSpec], kind: ChartKind, titles: [&str; 2]) -> Vec<ChartAxisSpec> {
    chart_axes(axes, kind)
        .into_iter()
        .zip(titles)
        .filter_map(|(a, title)| {
            let a = a?;
            (!title.is_empty() && a.title.as_deref() != Some(title)).then(|| ChartAxisSpec {
                title: Some(title.into()),
                ..a.clone()
            })
        })
        .collect()
}

fn apply_chart(app: &mut StudioApp, state: &DialogState) -> Result<()> {
    let kind = CHART_KINDS[state.selected("kind").min(CHART_KINDS.len() - 1)].0;
    let mut series = chart_series(state, kind)?;
    for (s, hex) in series
        .iter_mut()
        .zip(state.text("colors").split(',').map(str::trim))
    {
        if !hex.is_empty() {
            s.color =
                Some(srgb(parse_hex(hex).with_context(|| {
                    format!("\"{hex}\" is not a #RRGGBB color")
                })?));
        }
    }
    let slide_id = slide(app)?;
    let deck = app.session.deck();
    let old = match state.target_id {
        Some(id) => Some(
            deck.charts(slide_id)?
                .into_iter()
                .find(|c| c.shape_id == id)
                .context("The chart is gone")?,
        ),
        None => None,
    };
    let workbook_bytes = Some(crate::ops::chart_workbook(
        deck,
        old.as_ref(),
        kind,
        &series,
    )?);
    let legend = match LEGENDS[state.selected("legend").min(LEGENDS.len() - 1)].0 {
        "" => ChartLegendSpec {
            delete: true,
            ..Default::default()
        },
        pos => ChartLegendSpec {
            position: Some(pos.into()),
            ..Default::default()
        },
    };
    let labels = state.checked("labels");
    let had_labels = old.as_ref().is_some_and(|c| c.data_labels.is_some());
    let titles = [state.text("x_title").trim(), state.text("y_title").trim()];
    let payload = ChartEditPayload {
        kind: Some(kind),
        grouping: grouping_for(kind, GROUPINGS[state.selected("grouping").min(3)].0),
        title: Some(state.text("title").trim().to_owned()).filter(|s| !s.is_empty()),
        series: Some(series),
        workbook_bytes,
        legend: Some(legend),
        data_labels: (labels || had_labels).then(|| ChartDataLabelSpec {
            show_value: labels,
            delete: !labels,
            ..Default::default()
        }),
        axes: old
            .as_ref()
            .map(|c| titled_axes(&c.axes, kind, titles))
            .unwrap_or_default(),
        ..Default::default()
    };
    let xfrm = match state.target_id {
        Some(_) => None,
        None => {
            let size = &deck.summary().slide_size;
            let bounds = super::placement(size, ActionId::InsertChart);
            Some(canvas_edit::free_placement(
                &deck.shapes(slide_id)?,
                size,
                bounds.ext_cx,
                bounds.ext_cy,
            ))
        }
    };
    let edit = PptxEdit::UpsertChart {
        slide_id,
        shape_id: state.target_id,
        xfrm,
        payload: Box::new(payload),
    };
    let Some(shape_id) = state.target_id else {
        add_and_select(app, slide_id, &[edit], ActionId::InsertChart)?;
        // A new chart's axes exist only now, so their titles are a second step.
        if titles.iter().any(|t| !t.is_empty()) {
            let (_, chart) = selected_chart(app)?;
            let axes = titled_axes(&chart.axes, kind, titles);
            let payload = Box::new(ChartEditPayload {
                axes,
                ..Default::default()
            });
            let edit = PptxEdit::UpsertChart {
                slide_id,
                shape_id: Some(chart.shape_id),
                xfrm: None,
                payload,
            };
            edit_kept(app, &[edit], ActionId::EditChartData, chart.shape_id)?;
        }
        return Ok(());
    };
    edit_kept(app, &[edit], ActionId::EditChartData, shape_id)
}

/// Legend position (`r`, `b`, `t`, `l`, or empty for none) and data labels
/// of the selected chart; None keeps the current value.
pub fn set_chart_options(
    app: &mut StudioApp,
    legend: Option<&str>,
    labels: Option<bool>,
) -> Result<()> {
    let (slide_id, chart) = selected_chart(app)?;
    let payload = ChartEditPayload {
        legend: legend.map(|pos| match pos {
            "" => ChartLegendSpec {
                delete: true,
                ..Default::default()
            },
            pos => ChartLegendSpec {
                position: Some(pos.into()),
                ..Default::default()
            },
        }),
        data_labels: labels.map(|on| ChartDataLabelSpec {
            show_value: on,
            delete: !on,
            ..Default::default()
        }),
        ..Default::default()
    };
    let edit = PptxEdit::UpsertChart {
        slide_id,
        shape_id: Some(chart.shape_id),
        xfrm: None,
        payload: Box::new(payload),
    };
    edit_kept(app, &[edit], ActionId::EditChartData, chart.shape_id)
}

// --- Pictures

fn selected_picture(app: &StudioApp) -> Result<ShapeNode> {
    let shape = selected(app)
        .ok()
        .filter(|s| matches!(s.kind, ShapeKind::Picture { .. }));
    shape.context("Select a picture first")
}

fn picture_dialog(app: &StudioApp, action: ActionId) -> Result<DialogState> {
    let ko = app.ui.ko;
    let t = |en, kr| tr(ko, en, kr);
    let old = match action {
        ActionId::InsertPicture => None,
        _ => Some(selected_picture(app)?),
    };
    let (crop, effects) = match old.as_ref().map(|s| &s.kind) {
        Some(ShapeKind::Picture { crop, effects, .. }) => {
            (crop.unwrap_or_default(), effects.clone())
        }
        _ => (CropRect::default(), PictureEffects::default()),
    };
    let mut fields = vec![];
    if action != ActionId::CropPicture {
        fields.push(DialogField::file_list(
            "file",
            t("Picture file", "그림 파일"),
            app.browse_dir(),
            &PICTURE_EXTS,
        ));
    }
    let alt = |f: fn(&ShapeNode) -> &Option<String>| {
        old.as_ref().and_then(|s| f(s).clone()).unwrap_or_default()
    };
    fields.push(DialogField::text(
        "alt_title",
        t("Alt title", "대체 제목"),
        alt(|s| &s.alt_title),
    ));
    fields.push(DialogField::text(
        "alt_desc",
        t("Alt text", "대체 텍스트"),
        alt(|s| &s.alt_desc),
    ));
    let sides = [
        ("crop_l", t("Crop left", "왼쪽 자르기"), crop.left),
        ("crop_t", t("Crop top", "위쪽 자르기"), crop.top),
        ("crop_r", t("Crop right", "오른쪽 자르기"), crop.right),
        ("crop_b", t("Crop bottom", "아래쪽 자르기"), crop.bottom),
    ];
    for (id, label, v) in sides {
        fields.push(DialogField::number(
            id,
            label,
            f64::from(v) / 1000.,
            (Some(0.), Some(90.)),
            1.,
            "%",
        ));
    }
    fields.push(DialogField::checkbox(
        "grayscale",
        t("Grayscale", "회색조"),
        effects.grayscale,
    ));
    let opacity = effects.alpha_mod_fix.map_or(100., |a| f64::from(a) / 1000.);
    fields.push(DialogField::number(
        "opacity",
        t("Opacity", "불투명도"),
        opacity,
        (Some(0.), Some(100.)),
        5.,
        "%",
    ));
    let mut d = DialogState::new(DialogKind::PictureDialog, ko, action.label(ko), fields);
    d.target_id = old.map(|s| s.id);
    Ok(d)
}

/// Picture bytes, an SVG original when there is one, and the size in pixels.
pub type LoadedPicture = (Vec<u8>, Option<Vec<u8>>, (f64, f64));

/// Read a picture file. An SVG gets a PNG fallback of at most 1024 pixels per side.
pub fn load_picture(path: &Path) -> Result<LoadedPicture> {
    let raw = read_bounded(path, PICTURE_LIMIT)?;
    let info = bitefoundry_pptx::media::sniff_image(&raw);
    let svg = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("svg"));
    if svg || info.is_some_and(|i| i.mime == "image/svg+xml") {
        let (png, size) = crate::render::svg_to_png_fitted(&raw, 1024).context("Unreadable SVG")?;
        return Ok((png, Some(raw), size));
    }
    let info = info.context("Unsupported picture format")?;
    // A metafile without a placeable header has no size.
    let size = match (info.width, info.height) {
        (0, _) | (_, 0) => (4., 3.),
        (w, h) => (f64::from(w), f64::from(h)),
    };
    Ok((raw, None, size))
}

const MEDIA_EXTS: [&str; 9] = [
    "mp4", "m4a", "mp3", "wav", "ogg", "webm", "wmv", "wma", "mov",
];
const MEDIA_LIMIT: u64 = 256 * 1024 * 1024;
/// The poster a new clip shows until it plays: a dark frame with a play mark.
const MEDIA_POSTER: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="320" height="180"><rect width="320" height="180" fill="#1F2937"/><circle cx="160" cy="90" r="38" fill="#FFFFFF" fill-opacity="0.2"/><path d="M148 70 L148 110 L182 90 Z" fill="#FFFFFF"/></svg>"##;

/// The Audio / Video form: a file in the session's path scope and its box in points.
pub fn media_dialog(app: &StudioApp) -> DialogState {
    let ko = app.ui.ko;
    let t = |en, kr| tr(ko, en, kr);
    let fields = vec![
        DialogField::file_list(
            "file",
            t("Audio or video file", "오디오/비디오 파일"),
            app.browse_dir(),
            &MEDIA_EXTS,
        )
        .required(),
        DialogField::number(
            "width",
            t("Width", "너비"),
            480.,
            (Some(8.), Some(4000.)),
            10.,
            "pt",
        ),
        DialogField::number(
            "height",
            t("Height", "높이"),
            270.,
            (Some(8.), Some(4000.)),
            10.,
            "pt",
        ),
    ];
    DialogState::new(
        DialogKind::Custom("insert_media"),
        ko,
        ActionId::InsertMedia.label(ko),
        fields,
    )
}

/// Embed the chosen clip, sniffed from its bytes, centered on the slide.
fn apply_media(app: &mut StudioApp, state: &DialogState) -> Result<()> {
    let slide_id = slide(app)?;
    let path = picked(app, state, "file")?.context("Choose an audio or video file")?;
    let bytes = read_bounded(&path, MEDIA_LIMIT)?;
    let (kind, mime) = match bitefoundry_pptx::media::sniff_media(&bytes) {
        Some(format) => (format.kind, format.mime),
        None => {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default();
            let mime = bitefoundry_pptx::media::mime_for(ext)
                .context("Unsupported audio or video format")?;
            match mime.starts_with("audio/") {
                true => (MediaKind::Audio, mime),
                false => (MediaKind::Video, mime),
            }
        }
    };
    let (poster, _) = crate::render::svg_to_png_fitted(MEDIA_POSTER.as_bytes(), 320)?;
    let size = &app.session.deck().summary().slide_size;
    let emu = |id: &str, default: f64, max: i64| {
        let pt = state
            .number(id)
            .filter(|v| v.is_finite())
            .unwrap_or(default);
        ((pt.clamp(8., 4000.) * 12_700.).round() as i64).min(max)
    };
    let (cx, cy) = (
        emu("width", 480., size.cx_emu),
        emu("height", 270., size.cy_emu),
    );
    let xfrm = Transform2D {
        off_x: (size.cx_emu - cx) / 2,
        off_y: (size.cy_emu - cy) / 2,
        ext_cx: cx,
        ext_cy: cy,
        ..Default::default()
    };
    let media = MediaInput {
        kind,
        bytes,
        mime: Some(mime.into()),
        poster,
        name: path.file_name().map(|n| n.to_string_lossy().into_owned()),
    };
    let edit = PptxEdit::AddMedia {
        slide_id,
        xfrm,
        media,
    };
    add_and_select(app, slide_id, &[edit], ActionId::InsertMedia)
}

/// Native size at 96 dpi, shrunk to fit the picture box, centered on the slide.
fn fit_picture(app: &StudioApp, (w, h): (f64, f64)) -> Transform2D {
    let size = &app.session.deck().summary().slide_size;
    let (sw, sh) = (size.cx_emu as f64, size.cy_emu as f64);
    let (bw, bh) = (
        (PICTURE_BOX_PT.0 * 12_700.).min(sw * 0.9),
        (PICTURE_BOX_PT.1 * 12_700.).min(sh * 0.9),
    );
    let s = (bw / w).min(bh / h).min(9_525.);
    let (cx, cy) = ((w * s).round() as i64, (h * s).round() as i64);
    Transform2D {
        off_x: (size.cx_emu - cx) / 2,
        off_y: (size.cy_emu - cy) / 2,
        ext_cx: cx,
        ext_cy: cy,
        ..Default::default()
    }
}

fn apply_picture(app: &mut StudioApp, state: &DialogState) -> Result<()> {
    let pct = |id: &str| state.number(id).unwrap_or(0.).clamp(0., 90.);
    let [l, t, r, b] = ["crop_l", "crop_t", "crop_r", "crop_b"].map(pct);
    ensure!(
        l + r < 100. && t + b < 100.,
        "Crop must leave part of the picture: left + right and top + bottom stay under 100%"
    );
    let k = |v: f64| (v * 1000.).round() as i32;
    let crop = CropRect {
        left: k(l),
        top: k(t),
        right: k(r),
        bottom: k(b),
    };
    let opacity = state.number("opacity").unwrap_or(100.).clamp(0., 100.);
    let alpha_mod_fix = (opacity < 100.).then(|| k(opacity));
    let grayscale = state.checked("grayscale");
    let text = |id: &str| state.text(id).trim().to_owned();
    let slide_id = slide(app)?;
    let file = match state.field("file") {
        Some(_) => {
            let path = picked(app, state, "file")?.context("Choose a picture file")?;
            Some(load_picture(&path)?)
        }
        None => None,
    };
    let Some(shape_id) = state.target_id else {
        let (bytes, svg_bytes, size) = file.context("Choose a picture file")?;
        let edit = PptxEdit::AddPicture {
            slide_id,
            bytes,
            svg_bytes,
            xfrm: fit_picture(app, size),
            alt_title: Some(text("alt_title")).filter(|s| !s.is_empty()),
            alt_desc: Some(text("alt_desc")).filter(|s| !s.is_empty()),
            crop: [l, t, r, b].iter().any(|v| *v > 0.).then_some(crop),
            effects: PictureEffects {
                grayscale,
                alpha_mod_fix,
                ..Default::default()
            },
        };
        return add_and_select(app, slide_id, &[edit], ActionId::InsertPicture);
    };
    let ShapeKind::Picture { effects, .. } = selected_picture(app)?.kind else {
        unreachable!()
    };
    let action = if file.is_some() {
        ActionId::ReplacePicture
    } else {
        ActionId::CropPicture
    };
    let (bytes, svg_bytes) = file.map_or((None, None), |(b, s, _)| (Some(b), s));
    let edit = PptxEdit::UpdatePicture {
        slide_id,
        shape_id,
        bytes,
        svg_bytes,
        crop: Some(crop),
        alt_title: Some(text("alt_title")),
        alt_desc: Some(text("alt_desc")),
        effects: Some(PictureEffects {
            grayscale,
            alpha_mod_fix,
            ..effects
        }),
    };
    edit_kept(app, &[edit], action, shape_id)
}

// --- Hyperlinks

/// Shape, paragraph and run a link applies to: the caret's run while text is
/// being edited (the edit is committed first), else the first run.
fn link_target(app: &mut StudioApp) -> Result<(u32, usize, usize, Option<HyperlinkAction>)> {
    let slide_id = slide(app)?;
    let mut at = None;
    if let Some(d) = &app.manip.text_draft {
        let caret = d.plain.floor_char_boundary(app.editor.caret);
        let before = &d.plain[..caret];
        let col = caret - before.rfind('\n').map_or(0, |i| i + 1);
        at = Some((d.shape_id, before.matches('\n').count(), col));
        canvas_edit::finish_text(app, true)?;
    }
    let none = || anyhow::anyhow!("Select a shape with text first");
    let shape_id = at
        .map(|a| a.0)
        .or(app.ui.selected_shape_id)
        .ok_or_else(none)?;
    let shape =
        super::selected_shape(app.session.deck().shapes(slide_id)?, shape_id).ok_or_else(none)?;
    let ShapeKind::Shape {
        text: Some(body), ..
    } = shape.kind
    else {
        return Err(none());
    };
    let (p, col) = at.map_or((0, 0), |a| (a.1, a.2));
    let runs = &body.paragraphs.get(p).ok_or_else(none)?.runs;
    ensure!(!runs.is_empty(), "Type some text before adding a link");
    let mut seen = 0;
    let run = runs
        .iter()
        .position(|r| {
            seen += r.text.len();
            seen > col
        })
        .unwrap_or(runs.len() - 1);
    Ok((shape_id, p, run, runs[run].hyperlink.clone()))
}

fn hyperlink_dialog(app: &mut StudioApp) -> Result<DialogState> {
    let (shape_id, p, run, link) = link_target(app)?;
    let ko = app.ui.ko;
    let t = |en, kr| tr(ko, en, kr);
    let slides = app.session.deck().slides();
    let names: Vec<String> = slides
        .iter()
        .enumerate()
        .map(|(i, s)| {
            format!(
                "{}. {}",
                i + 1,
                s.title.as_deref().unwrap_or(t("(untitled)", "(제목 없음)"))
            )
        })
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let (mode, url, target) = match &link {
        Some(HyperlinkAction::External(url)) => (0, url.clone(), None),
        Some(HyperlinkAction::SlideJump {
            target_slide_id, ..
        }) => (1, String::new(), Some(*target_slide_id)),
        _ => (0, String::new(), None),
    };
    let target = target
        .and_then(|id| slides.iter().position(|s| s.slide_id == id))
        .unwrap_or(0);
    let mut d = DialogState::new(
        DialogKind::HyperlinkEditor,
        ko,
        ActionId::InsertHyperlink.label(ko),
        vec![
            DialogField::choice(
                "mode",
                t("Link to", "연결 대상"),
                &[
                    t("Web address", "웹 주소"),
                    t("Slide in this deck", "이 문서의 슬라이드"),
                    t("Remove link", "링크 제거"),
                ],
                mode,
            ),
            DialogField::text("url", t("Address", "주소"), url).placeholder("https://"),
            DialogField::select("slide", t("Slide", "슬라이드"), &names, target),
        ],
    );
    d.secondary_label = link.is_some().then(|| t("Remove link", "링크 제거").into());
    d.target_id = Some(shape_id);
    d.payload_tag = format!("{p}:{run}");
    Ok(d)
}

/// A web address safe to store and open: script and data schemes are
/// refused, and a bare host gets `https://`.
pub fn checked_url(raw: &str) -> Result<String> {
    let url = raw.trim();
    ensure!(!url.is_empty(), "Enter a web address");
    ensure!(
        !url.chars().any(char::is_control),
        "The address has control characters"
    );
    let scheme = url
        .split_once(':')
        .map(|(s, _)| s.trim().to_ascii_lowercase());
    ensure!(
        !matches!(scheme.as_deref(), Some("javascript" | "vbscript" | "data")),
        "Script and data links are not allowed"
    );
    let known = scheme
        .is_some_and(|s| ["http", "https", "mailto", "ftp", "file", "tel"].contains(&s.as_str()));
    Ok(if known || url.contains("://") {
        url.to_owned()
    } else {
        format!("https://{url}")
    })
}

fn apply_hyperlink(app: &mut StudioApp, state: &DialogState, remove: bool) -> Result<()> {
    let slide_id = slide(app)?;
    let shape_id = state.target_id.context("Select a shape with text first")?;
    let (p, run) = state
        .payload_tag
        .split_once(':')
        .and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))
        .unwrap_or((0, 0));
    let action = match state.selected("mode") {
        _ if remove => None,
        2 => None,
        1 => {
            let s = app
                .session
                .deck()
                .slides()
                .get(state.selected("slide"))
                .context("Choose a slide")?;
            Some(HyperlinkAction::SlideJump {
                rel_id: String::new(),
                target_slide_id: s.slide_id,
            })
        }
        _ => Some(HyperlinkAction::External(checked_url(state.text("url"))?)),
    };
    let edit = PptxEdit::SetHyperlink {
        slide_id,
        shape_id,
        paragraph: p,
        run,
        action,
    };
    edit_kept(app, &[edit], ActionId::InsertHyperlink, shape_id)
}

/// Follow the first link of the selected shape: open a web address in the
/// browser, or go to the linked slide.
pub fn open_selected_hyperlink(app: &mut StudioApp) -> Result<()> {
    let link = selected(app).ok().and_then(|s| match s.kind {
        ShapeKind::Shape {
            text: Some(body), ..
        } => body
            .paragraphs
            .into_iter()
            .flat_map(|p| p.runs)
            .find_map(|r| r.hyperlink),
        _ => None,
    });
    match link.context("The selection has no link")? {
        HyperlinkAction::External(url) => {
            let url = checked_url(&url)?;
            bitefoundry_runtime::desktop::open_external_url(&url)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
        }
        HyperlinkAction::SlideJump {
            target_slide_id, ..
        } => app.select_slide(target_slide_id),
        HyperlinkAction::Builtin(action) => anyhow::bail!("{action} works only in the slide show"),
    }
    Ok(())
}

// --- Slide background

fn background_dialog(ko: bool) -> DialogState {
    let t = |en, kr| tr(ko, en, kr);
    let mut d = DialogState::new(
        DialogKind::FormatBackground,
        ko,
        ActionId::FormatBackground.label(ko),
        vec![
            DialogField::choice(
                "mode",
                t("Fill", "채우기"),
                &[
                    t("Solid", "단색"),
                    t("Gradient", "그라데이션"),
                    t("Pattern", "무늬"),
                    t("Reset", "원래대로"),
                ],
                0,
            ),
            DialogField::color("color1", t("Color", "색"), "#FFFFFF", false),
            DialogField::color("color2", t("Second color", "두 번째 색"), "#4472C4", false),
            DialogField::number(
                "angle",
                t("Angle", "각도"),
                90.,
                (Some(0.), Some(359.)),
                15.,
                "°",
            ),
            DialogField::select("pattern", t("Pattern", "무늬"), &PATTERNS, 0),
        ],
    );
    d.confirm_label = t("Apply", "적용").into();
    d.secondary_label = Some(t("Apply to all", "모두 적용").into());
    d
}

fn apply_background(app: &mut StudioApp, state: &DialogState, all: bool) -> Result<()> {
    let color = |id: &str| {
        let hex = state.text(id);
        parse_hex(hex).with_context(|| format!("\"{hex}\" is not a #RRGGBB color"))
    };
    let fill = match state.selected("mode") {
        0 => FillSpec::Solid(srgb(color("color1")?)),
        1 => gradient_fill(
            color("color1")?,
            color("color2")?,
            state.number("angle").unwrap_or(0.) as i32,
        ),
        2 => FillSpec::Pattern {
            preset: PATTERNS[state.selected("pattern").min(PATTERNS.len() - 1)].into(),
            fg: Some(srgb(color("color2")?)),
            bg: Some(srgb(color("color1")?)),
        },
        _ => FillSpec::Inherit,
    };
    let ids: Vec<u32> = if all {
        app.session
            .deck()
            .slides()
            .iter()
            .map(|s| s.slide_id)
            .collect()
    } else {
        vec![slide(app)?]
    };
    let edits: Vec<_> = ids
        .into_iter()
        .map(|slide_id| PptxEdit::SetSlideBackground {
            slide_id,
            fill: fill.clone(),
        })
        .collect();
    app.apply_labeled_edits(
        &edits,
        Some(ActionId::FormatBackground.label(app.ui.ko)),
        None,
    )?;
    Ok(())
}

// --- Template fill

fn body_texts(body: &TextBody, out: &mut Vec<String>) {
    out.extend(
        body.paragraphs
            .iter()
            .map(|p| p.runs.iter().map(|r| r.text.as_str()).collect()),
    );
}

fn shape_texts(shapes: &[ShapeNode], out: &mut Vec<String>) {
    for s in shapes {
        match &s.kind {
            ShapeKind::Shape {
                text: Some(body), ..
            } => body_texts(body, out),
            ShapeKind::Group { children, .. } => shape_texts(children, out),
            ShapeKind::GraphicFrame(GraphicFrameKind::Table(t)) => {
                for cell in t.rows.iter().flat_map(|r| &r.cells) {
                    body_texts(&cell.text, out);
                }
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::SmartArt { nodes, .. }) => {
                out.extend(nodes.iter().map(|n| n.text.clone()));
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::Chart(c)) => {
                out.extend(c.title.clone());
                for s in &c.series {
                    out.push(s.name.clone());
                    out.extend(s.categories.iter().cloned());
                }
            }
            _ => {}
        }
    }
}

/// Every `{{key}}` in slide text, tables, SmartArt, charts and notes, with
/// how often it occurs.
pub fn template_keys(deck: &PptxDeck) -> BTreeMap<String, usize> {
    let mut texts = vec![];
    for s in deck.slides() {
        if let Ok(shapes) = deck.shapes(s.slide_id) {
            shape_texts(&shapes, &mut texts);
        }
        if let Ok(Some(notes)) = deck.notes(s.slide_id) {
            body_texts(&notes.body, &mut texts);
        }
    }
    let mut keys = BTreeMap::new();
    for text in &texts {
        let mut rest = text.as_str();
        while let Some(i) = rest.find("{{") {
            rest = &rest[i + 2..];
            let Some(j) = rest.find("}}") else { break };
            let key = &rest[..j];
            if !key.is_empty() && !key.contains(['{', '}', '\n']) {
                *keys.entry(key.to_owned()).or_insert(0) += 1;
                rest = &rest[j + 2..];
            }
        }
    }
    keys
}

fn template_dialog(app: &StudioApp) -> DialogState {
    let ko = app.ui.ko;
    let t = |en, kr| tr(ko, en, kr);
    let title = ActionId::FillTemplate.label(ko);
    let keys = template_keys(app.session.deck());
    if keys.is_empty() {
        let msg = t(
            "No {{key}} placeholders in this deck.",
            "이 문서에는 {{key}} 자리 표시자가 없습니다.",
        );
        return DialogState::confirm(DialogKind::FillTemplate, ko, title, msg, t("Close", "닫기"));
    }
    let fields = keys
        .iter()
        .map(|(k, n)| DialogField::text(k, &format!("{{{{{k}}}}} ×{n}"), ""))
        .collect();
    let mut d = DialogState::new(DialogKind::FillTemplate, ko, title, fields);
    d.confirm_label = t("Fill", "채우기").into();
    d
}

fn apply_template(app: &mut StudioApp, state: &DialogState) -> Result<()> {
    let values: BTreeMap<String, String> = state
        .fields
        .iter()
        .map(|f| (f.id.clone(), state.text(&f.id).to_owned()))
        .filter(|(_, v)| !v.is_empty())
        .collect();
    if values.is_empty() {
        return Ok(());
    }
    let count = |app: &StudioApp| -> usize {
        template_keys(app.session.deck())
            .iter()
            .filter(|(k, _)| values.contains_key(*k))
            .map(|(_, n)| n)
            .sum()
    };
    let before = count(app);
    let edit = PptxEdit::FillTemplate {
        values: values.clone(),
    };
    app.apply_labeled_edits(&[edit], Some(ActionId::FillTemplate.label(app.ui.ko)), None)?;
    let n = before.saturating_sub(count(app));
    let msg = if app.ui.ko {
        format!("자리 표시자 {n}개를 바꿨습니다")
    } else {
        format!("Replaced {n} placeholders")
    };
    app.toasts.success(msg);
    Ok(())
}

// --- Markdown import

fn markdown_dialog(app: &StudioApp) -> DialogState {
    let ko = app.ui.ko;
    let t = |en, kr| tr(ko, en, kr);
    let mut d = DialogState::new(
        DialogKind::ImportMarkdown,
        ko,
        ActionId::ImportMarkdown.label(ko),
        vec![
            DialogField::file_list(
                "file",
                t("Markdown file", "마크다운 파일"),
                app.browse_dir(),
                &["md", "markdown", "txt"],
            ),
            DialogField::multiline("text", t("Or paste Markdown", "또는 마크다운 붙여넣기"), ""),
        ],
    );
    d.confirm_label = t("Import", "가져오기").into();
    d
}

fn apply_markdown(app: &mut StudioApp, state: &DialogState) -> Result<()> {
    let typed = state.text("text");
    let md = if typed.trim().is_empty() {
        let path =
            picked(app, state, "file")?.context("Choose a Markdown file or paste Markdown")?;
        String::from_utf8(read_bounded(&path, MARKDOWN_LIMIT)?)
            .context("Markdown must be UTF-8 text")?
    } else {
        typed.to_owned()
    };
    let first = app.session.deck().slides().len();
    let edits = crate::export::import_markdown_edits(app.session.deck(), &md)?;
    ensure!(!edits.is_empty(), "No slides found in the Markdown");
    app.apply_labeled_edits(
        &edits,
        Some(ActionId::ImportMarkdown.label(app.ui.ko)),
        Some(first),
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Catalogs for pickers, galleries and the Format drawer.

/// The standard color row under the theme colors.
pub const STANDARD_COLORS: [[u8; 3]; 10] = [
    [0xC0, 0x00, 0x00],
    [0xFF, 0x00, 0x00],
    [0xFF, 0xC0, 0x00],
    [0xFF, 0xFF, 0x00],
    [0x92, 0xD0, 0x50],
    [0x00, 0xB0, 0x50],
    [0x00, 0xB0, 0xF0],
    [0x00, 0x70, 0xC0],
    [0x00, 0x20, 0x60],
    [0x70, 0x30, 0xA0],
];

const THEME_KEYS: [&str; 12] = [
    "dk1", "lt1", "dk2", "lt2", "accent1", "accent2", "accent3", "accent4", "accent5", "accent6",
    "hlink", "folHlink",
];

/// Theme colors of the deck's first slide, then rows 80, 60 and 40 percent
/// lighter and 25 and 50 percent darker of the ten main ones.
pub fn theme_colors(deck: &PptxDeck) -> Vec<(String, [u8; 3])> {
    let Some(theme) = deck
        .slides()
        .first()
        .and_then(|s| deck.slide_resolved(s.slide_id).ok())
        .map(|r| r.slide.theme)
    else {
        return vec![];
    };
    let base: Vec<(&str, [u8; 3])> = THEME_KEYS
        .iter()
        .filter_map(|k| theme.colors.get(*k).map(|c| (*k, [c.r, c.g, c.b])))
        .collect();
    let mut out: Vec<_> = base.iter().map(|(k, c)| (k.to_string(), *c)).collect();
    for (label, f) in [
        ("+80%", 0.8),
        ("+60%", 0.6),
        ("+40%", 0.4),
        ("-25%", -0.25),
        ("-50%", -0.5),
    ] {
        for (k, c) in base
            .iter()
            .filter(|(k, _)| !k.ends_with("lnk") && !k.ends_with("Hlink"))
        {
            let v = c.map(|v| {
                let v = f64::from(v);
                (if f > 0. {
                    v + (255. - v) * f
                } else {
                    v * (1. + f)
                })
                .round() as u8
            });
            out.push((format!("{k} {label}"), v));
        }
    }
    out
}

/// Remember a used color, most recent first, at most eight.
pub fn record_recent_color(app: &mut StudioApp, rgb: [u8; 3]) {
    let recent = &mut app.ui.recent_colors;
    recent.retain(|c| *c != rgb);
    recent.insert(0, rgb);
    recent.truncate(8);
}

/// A `#RRGGBB` fill at `opacity` percent.
pub fn color_fill(hex: &str, opacity: f64) -> Option<FillSpec> {
    let rgb = parse_hex(hex)?;
    let alpha = (opacity < 100.)
        .then(|| ColorTransform::Alpha((opacity.clamp(0., 100.) * 1000.).round() as i32));
    Some(FillSpec::Solid(ColorSpec::Srgb(
        rgb,
        alpha.into_iter().collect(),
    )))
}

/// A two-stop linear gradient at `angle` degrees.
pub fn gradient_fill(from: [u8; 3], to: [u8; 3], angle: i32) -> FillSpec {
    FillSpec::Gradient {
        stops: vec![(0, srgb(from)), (100_000, srgb(to))],
        angle_60k: Some(angle.rem_euclid(360) * 60_000),
        path: None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShapePresetItem {
    pub preset: &'static str,
    pub label_en: &'static str,
    pub label_ko: &'static str,
    pub category: &'static str,
    pub is_connector: bool,
}

const fn item(
    preset: &'static str,
    label_en: &'static str,
    label_ko: &'static str,
    category: &'static str,
) -> ShapePresetItem {
    ShapePresetItem {
        preset,
        label_en,
        label_ko,
        category,
        is_connector: false,
    }
}

const fn line(
    preset: &'static str,
    label_en: &'static str,
    label_ko: &'static str,
) -> ShapePresetItem {
    ShapePresetItem {
        is_connector: true,
        ..item(preset, label_en, label_ko, "Lines")
    }
}

/// Shape and connector presets of the shape gallery by category.
pub const SHAPE_GALLERY: &[ShapePresetItem] = &[
    item("rect", "Rectangle", "사각형", "Basic"),
    item("roundRect", "Rounded rectangle", "둥근 사각형", "Basic"),
    item("ellipse", "Oval", "타원", "Basic"),
    item("triangle", "Triangle", "삼각형", "Basic"),
    item("rtTriangle", "Right triangle", "직각 삼각형", "Basic"),
    item("diamond", "Diamond", "다이아몬드", "Basic"),
    item("parallelogram", "Parallelogram", "평행 사변형", "Basic"),
    item("trapezoid", "Trapezoid", "사다리꼴", "Basic"),
    item("pentagon", "Pentagon", "오각형", "Basic"),
    item("hexagon", "Hexagon", "육각형", "Basic"),
    item("octagon", "Octagon", "팔각형", "Basic"),
    item("frame", "Frame", "액자", "Basic"),
    item("donut", "Donut", "도넛", "Basic"),
    item("plus", "Plus", "더하기 기호", "Basic"),
    item("cloud", "Cloud", "구름", "Basic"),
    item("heart", "Heart", "하트", "Basic"),
    line("line", "Line", "선"),
    line("straightConnector1", "Straight arrow", "직선 화살표"),
    line("bentConnector3", "Elbow connector", "꺾인 연결선"),
    line("curvedConnector3", "Curved connector", "곡선 연결선"),
    item("rightArrow", "Right arrow", "오른쪽 화살표", "Block arrows"),
    item("leftArrow", "Left arrow", "왼쪽 화살표", "Block arrows"),
    item("upArrow", "Up arrow", "위쪽 화살표", "Block arrows"),
    item("downArrow", "Down arrow", "아래쪽 화살표", "Block arrows"),
    item(
        "leftRightArrow",
        "Left-right arrow",
        "양방향 화살표",
        "Block arrows",
    ),
    item(
        "upDownArrow",
        "Up-down arrow",
        "위아래 화살표",
        "Block arrows",
    ),
    item("chevron", "Chevron", "갈매기형 수장", "Block arrows"),
    item(
        "homePlate",
        "Pentagon arrow",
        "오각형 화살표",
        "Block arrows",
    ),
    item("bentArrow", "Bent arrow", "굽은 화살표", "Block arrows"),
    item("uturnArrow", "U-turn arrow", "U자형 화살표", "Block arrows"),
    item(
        "wedgeRectCallout",
        "Rectangular callout",
        "사각형 설명선",
        "Callouts",
    ),
    item(
        "wedgeRoundRectCallout",
        "Rounded callout",
        "둥근 설명선",
        "Callouts",
    ),
    item(
        "wedgeEllipseCallout",
        "Oval callout",
        "타원형 설명선",
        "Callouts",
    ),
    item("cloudCallout", "Cloud callout", "구름 설명선", "Callouts"),
    item(
        "star4",
        "4-point star",
        "포인트가 4개인 별",
        "Stars and banners",
    ),
    item(
        "star5",
        "5-point star",
        "포인트가 5개인 별",
        "Stars and banners",
    ),
    item(
        "star8",
        "8-point star",
        "포인트가 8개인 별",
        "Stars and banners",
    ),
    item("ribbon", "Ribbon down", "아래쪽 리본", "Stars and banners"),
    item("ribbon2", "Ribbon up", "위쪽 리본", "Stars and banners"),
    item("flowChartProcess", "Process", "순서도: 처리", "Flowchart"),
    item("flowChartDecision", "Decision", "순서도: 판단", "Flowchart"),
    item(
        "flowChartTerminator",
        "Terminator",
        "순서도: 수행의 시작/종료",
        "Flowchart",
    ),
    item(
        "flowChartInputOutput",
        "Data",
        "순서도: 데이터",
        "Flowchart",
    ),
    item("flowChartDocument", "Document", "순서도: 문서", "Flowchart"),
];

/// Built-in table styles by GUID and name, light to dark.
pub fn table_style_presets() -> &'static [(&'static str, &'static str)] {
    &[
        (
            "{5940675A-B579-460E-94D1-54222C63F5DA}",
            "No Style, Table Grid",
        ),
        ("{9D7B26C5-4107-4FEC-AEDC-1716B250A1EF}", "Light Style 1"),
        (
            "{3B4B98B0-60AC-42C2-AFA5-B58CD77FA1E5}",
            "Light Style 1 - Accent 1",
        ),
        (
            "{69012ECD-51FC-41F1-AA8D-1B2483CD663E}",
            "Light Style 2 - Accent 1",
        ),
        (
            "{BC89EF96-8CEA-46FF-86C4-4CE0E7609802}",
            "Light Style 3 - Accent 1",
        ),
        (
            "{D113A9D2-9D6B-4929-AA2D-F23B5EE8CBE7}",
            "Themed Style 2 - Accent 1",
        ),
        (
            "{B301B821-A1FF-4177-AEE7-76D212191A09}",
            "Medium Style 1 - Accent 1",
        ),
        ("{073A0DAA-6AF3-43AB-8588-CEC1D06C72B9}", "Medium Style 2"),
        (
            "{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}",
            "Medium Style 2 - Accent 1",
        ),
        (
            "{21E4AEA4-8DFA-4A89-87EB-49C32662AFE0}",
            "Medium Style 2 - Accent 2",
        ),
        (
            "{00A15C55-8517-42AA-B614-E9B94910E393}",
            "Medium Style 2 - Accent 4",
        ),
        (
            "{93296810-A885-4BE3-A3E7-6D5BEEA58F35}",
            "Medium Style 2 - Accent 6",
        ),
        (
            "{6E25E649-3F16-4E02-A733-19D2CDBF48F0}",
            "Medium Style 3 - Accent 1",
        ),
        (
            "{69CF1AB2-1976-4502-BF36-3FF5EA218861}",
            "Medium Style 4 - Accent 1",
        ),
        ("{E8034E78-7F5D-4C2E-B375-FC64B27BC917}", "Dark Style 1"),
        (
            "{125E5076-3810-47DD-B79F-674D7AD40C01}",
            "Dark Style 1 - Accent 1",
        ),
        (
            "{0660B408-B3CF-4A94-85FC-2B1E0A45F4A2}",
            "Dark Style 2 - Accent 1/Accent 2",
        ),
    ]
}

const CURATED_FONTS: [&str; 12] = [
    "Calibri",
    "Arial",
    "Segoe UI",
    "Malgun Gothic",
    "NanumGothic",
    "Noto Sans KR",
    "Georgia",
    "Times New Roman",
    "Consolas",
    "Courier New",
    "Aptos",
    "Noto Sans CJK KR",
];

/// Curated fonts, then installed families sorted and unique, whose names
/// contain `filter` regardless of case.
pub fn filtered_fonts(fonts: Option<&cosmic_text::FontSystem>, filter: &str) -> Vec<String> {
    let installed: BTreeSet<String> = fonts
        .map(|f| {
            f.db()
                .faces()
                .filter_map(|face| face.families.first().map(|(n, _)| n.clone()))
                .collect()
        })
        .unwrap_or_default();
    let needle = filter.trim().to_lowercase();
    CURATED_FONTS
        .iter()
        .map(|s| s.to_string())
        .chain(
            installed
                .into_iter()
                .filter(|n| !CURATED_FONTS.contains(&n.as_str())),
        )
        .filter(|n| n.to_lowercase().contains(&needle))
        .collect()
}

// ---------------------------------------------------------------------------
// Popovers that `chrome::popover_items` leaves empty.

/// Rows and columns of the Insert Table grid.
pub(super) const GRID: (usize, usize) = (6, 8);
/// Paste special modes in `clipboard::PasteMode` order.
pub(super) const PASTE_SPECIAL: [(&str, &str); 3] = [
    ("Keep source formatting", "원본 서식 유지"),
    ("Keep text only", "텍스트만 유지"),
    ("Picture", "그림"),
];

/// Paint the table grid, table style and paste special popovers. Returns
/// whether the open popover was one of them.
pub fn paint_popover_extra(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) -> bool {
    match view.ui.active_popover {
        Some(RibbonPopover::TableGridPicker { hover }) => {
            paint_table_grid_popover(view, ctx, hits, hover)
        }
        Some(RibbonPopover::TableStylePicker) => {
            let names: Vec<&str> = table_style_presets().iter().map(|s| s.1).collect();
            paint_list_popover(view, ctx, hits, ActionId::TableStyleGallery, &names, 3)
        }
        Some(RibbonPopover::PasteSpecialMenu) => {
            let names = PASTE_SPECIAL.map(|(en, kr)| tr(view.ui.ko, en, kr));
            paint_list_popover(view, ctx, hits, ActionId::PasteSpecial, &names, 1)
        }
        _ => return false,
    }
    true
}

fn popover_card(
    bar: &mut Chrome<'_, '_>,
    view: &StudioFrameView<'_>,
    anchor: ActionId,
    (w, h): (u16, u16),
) -> Rect {
    let area = bar.area;
    let x = bar
        .hits
        .find_rect(|h| *h == StudioHit::Action(anchor))
        .map_or(view.layout.top.x, |r| r.x);
    let (w, h) = (w.min(area.width), h.min(area.height));
    let card = Rect::new(
        x.clamp(area.x, area.right() - w),
        view.layout.top.bottom().clamp(area.y, area.bottom() - h),
        w,
        h,
    );
    bar.card(card, false);
    card.inner(Margin::new(1, 1))
}

/// An 8 x 6 grid of `StudioHit::TableGridCell(row, col)` under the Table
/// button, lit up to the hovered cell, with a "rows × cols Table" label.
pub fn paint_table_grid_popover(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
    (hr, hc): (usize, usize),
) {
    let area = view.layout.top.union(view.layout.status);
    if area.is_empty() {
        return;
    }
    let mut bar = Chrome::new(view, area, ctx, hits);
    let p = view.palette;
    let inner = popover_card(
        &mut bar,
        view,
        ActionId::InsertTable,
        (GRID.1 as u16 * 3 + 2, GRID.0 as u16 + 3),
    );
    let label = format!("{} × {} {}", hr + 1, hc + 1, tr(view.ui.ko, "Table", "표"));
    bar.center(
        Rect { height: 1, ..inner },
        &label,
        p.ink,
        UiFontRole::Secondary,
    );
    for (r, c) in (0..GRID.0).flat_map(|r| (0..GRID.1).map(move |c| (r, c))) {
        let cell =
            Rect::new(inner.x + c as u16 * 3, inner.y + 1 + r as u16, 3, 1).intersection(inner);
        if cell.is_empty() {
            continue;
        }
        bar.register(cell, StudioHit::TableGridCell(r, c));
        let on = r <= hr && c <= hc;
        let [x, y, w, h] = bar.px(cell);
        let rect = [x + 2., y + 2., w - 4., h - 4.];
        bar.ctx.surf.fill_rounded_rect(
            rect,
            2.,
            if on { p.accent_soft_hover } else { p.chrome_bg },
        );
        bar.ctx
            .surf
            .stroke_rounded_rect(rect, 2., 1., if on { p.accent } else { p.border_strong });
    }
}

fn paint_list_popover(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
    anchor: ActionId,
    names: &[&str],
    cols: usize,
) {
    let area = view.layout.top.union(view.layout.status);
    if area.is_empty() || names.is_empty() {
        return;
    }
    let mut bar = Chrome::new(view, area, ctx, hits);
    let p = view.palette;
    let width = 30;
    let rows = names.len().div_ceil(cols) as u16;
    let inner = popover_card(&mut bar, view, anchor, (cols as u16 * width + 2, rows + 2));
    for (i, name) in names.iter().enumerate() {
        let r = Rect::new(
            inner.x + (i % cols) as u16 * width,
            inner.y + (i / cols) as u16,
            width,
            1,
        )
        .intersection(inner);
        if r.is_empty() {
            continue;
        }
        // Both lists change the deck, so --read-only shows them disabled.
        let hit = StudioHit::PopoverItem(i);
        if !view.read_only {
            bar.register(r, hit);
            if view.ui.popover_selected == i || bar.hover == Some(hit) {
                bar.pill(r, p.accent_soft_hover);
            }
        }
        let mut text = r.inner(Margin::new(1, 0));
        if anchor == ActionId::TableStyleGallery {
            let swatch = chrome::columns(&mut text, 3);
            let color = match name.split(' ').next() {
                Some("Dark") => [0x26, 0x26, 0x26, 255],
                Some("Medium" | "Themed") => [0x44, 0x72, 0xC4, 255],
                Some("Light") => [0xD9, 0xE2, 0xF3, 255],
                _ => [255, 255, 255, 255],
            };
            let [x, y, w, h] = bar.px(swatch);
            let rect = [x, y + h * 0.2, w - 4., h * 0.6];
            bar.ctx.surf.fill_rounded_rect(rect, 2., color);
            bar.ctx
                .surf
                .stroke_rounded_rect(rect, 2., 1., p.border_strong);
        }
        let ink = if view.read_only { p.subtle } else { p.ink };
        bar.label(text, name, ink, UiFontRole::Secondary);
    }
}

/// Apply table style `index` of `table_style_presets` to the selected table.
pub fn choose_table_style(app: &mut StudioApp, index: usize) -> Result<()> {
    ensure!(!app.read_only, "writes disabled by --read-only");
    let (id, _) = table_style_presets()
        .get(index)
        .context("No such table style")?;
    super::format_drawer::apply_table_format(
        app,
        super::format_drawer::TableFormatPatch::StyleId((*id).into()),
    )
}

/// Run paste special item `index` of `PASTE_SPECIAL`.
pub fn paste_special(app: &mut StudioApp, index: usize) -> Result<()> {
    use super::clipboard::PasteMode;
    ensure!(!app.read_only, "writes disabled by --read-only");
    let mode = match index {
        0 => PasteMode::KeepSource,
        1 => PasteMode::PlainText,
        2 => PasteMode::Picture,
        _ => anyhow::bail!("No such paste mode"),
    };
    super::clipboard::paste_special(app, mode)
}

#[test]
fn style_clicks_leave_geometry_open_and_only_changed_coordinates_round_trip() -> Result<()> {
    use ratatui::crossterm::event::KeyEvent;
    let mut app = StudioApp::blank(false, false)?;
    app.perform_action(ActionId::InsertRect);
    let slide_id = app.ui.selected_slide_id;
    let shape_id = app.ui.selected_shape_id.unwrap();
    let x = Transform2D {
        off_x: 456789,
        off_y: 234567,
        ext_cx: 1876543,
        ext_cy: 2345689,
        rot_60k: 123456,
        ..Default::default()
    };
    apply(
        &mut app,
        &[PptxEdit::MoveResizeRotateShape {
            slide_id,
            shape_id,
            xfrm: x,
        }],
        [shape_id].into(),
    )?;
    open(&mut app)?;
    let draft = app.draft.clone();
    handle(
        &mut app,
        &Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)),
    )?;
    assert_eq!(app.draft, draft);
    submit(&mut app, Some(0))?;
    submit(&mut app, Some(1))?;
    assert!(active(&app.frame_view()));
    assert_eq!(transform(&selected(&app)?), Some(x));
    let area = ratatui::layout::Rect::new(0, 0, 140, 40);
    let mut compositor = super::StudioCompositor::default();
    let cursor = app
        .paint_pixel_regions(
            &mut compositor,
            bitefoundry_media::TerminalImageProtocol::Kitty,
            (8, 16),
            area,
        )
        .unwrap();
    assert!(cursor.is_some());
    let mut fields = TransformDraft::from(&x).fields();
    fields[0] = "2.5".into();
    handle(&mut app, &Event::Paste(fields.join(" ")))?;
    submit(&mut app, None)?;
    assert_eq!(
        transform(&selected(&app)?),
        Some(Transform2D { off_x: 31750, ..x })
    );
    Ok(())
}
