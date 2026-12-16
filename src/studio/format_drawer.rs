//! Pixel and terminal inspectors share field order, values and hit rectangles.
//! The rows follow the selection (slide, text, shape, table, picture, chart,
//! connector or group) and every row is reachable from the keyboard.
use super::{
    canvas_edit::{self, apply, selection, transform},
    chrome::Chrome,
    dialogs::parse_hex,
    input::InputOutcome,
    popovers::{self, TransformDraft},
    ActionId, EditMode, StudioApp, StudioFrameView, StudioHit,
};
use anyhow::{bail, ensure, Context, Result};
use bitefoundry_pixel_ui::{DrawCtx, UiFontRole};
use bitefoundry_pptx::{
    AutofitMode, BulletSpec, ColorSpec, ColorTransform, FillSpec, GlowSpec, GraphicFrameKind,
    LineEndSpec, LineSpec, MediaKind, PptxEdit, ShadowSpec, ShapeGeom, ShapeKind, ShapeNode,
    TableCell, TableData, TextAlign, TextAnchor, TextBody, TextSpacing, TextStyle,
};
use bitefoundry_tui_mouse::HitMap;
use ratatui::{
    crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind},
    layout::{Margin, Rect},
    style::{Color, Modifier},
    widgets::Paragraph,
    Frame,
};

pub(super) const FONTS: [&str; 6] = [
    "Calibri",
    "Arial",
    "Segoe UI",
    "Malgun Gothic",
    "Georgia",
    "Consolas",
];
pub(super) const COLORS: [[u8; 3]; 10] = [
    [29, 36, 48],
    [255, 255, 255],
    [110, 124, 145],
    [40, 82, 155],
    [28, 155, 210],
    [0, 132, 121],
    [112, 166, 65],
    [241, 177, 49],
    [221, 77, 48],
    [133, 81, 176],
];
const LINE_SPACINGS: [u32; 4] = [100_000, 115_000, 150_000, 200_000];
const PARAGRAPH_SPACES: [f32; 5] = [0., 6., 12., 18., 24.];
const ANCHORS: [&str; 3] = ["t", "ctr", "b"];
const DIRECTIONS: [&str; 4] = ["horz", "vert", "vert270", "eaVert"];
const AUTOFITS: [&str; 3] = ["none", "norm", "shape"];
/// Left, right, top and bottom insets in points; the first is the default.
const MARGINS: [[f32; 4]; 3] = [[7.2, 7.2, 3.6, 3.6], [0.; 4], [14.4, 14.4, 7.2, 7.2]];
const DASHES: [&str; 8] = [
    "solid",
    "dash",
    "dot",
    "dashDot",
    "lgDash",
    "lgDashDot",
    "sysDash",
    "sysDot",
];
const LINE_ENDS: [&str; 6] = ["none", "triangle", "stealth", "diamond", "oval", "arrow"];
const OPACITIES: [f32; 4] = [1., 0.75, 0.5, 0.25];
/// Legend positions; empty hides the legend.
const LEGENDS: [&str; 5] = ["r", "b", "t", "l", ""];
const BORDERS: [&str; 4] = ["lnL", "lnR", "lnT", "lnB"];
/// 1584 pt, the largest line width and paragraph spacing the format accepts.
const MAX_PT: f32 = 1584.;

#[derive(Clone, Debug, PartialEq)]
pub enum TextFormatPatch {
    Font(String),
    Size(u32),
    Bold(bool),
    Italic(bool),
    Underline(bool),
    Align(TextAlign),
    Bullets(bool),
    Color(Option<[u8; 3]>),
    Strikethrough(bool),
    Subscript(bool),
    Superscript(bool),
    Numbering(bool),
    IndentDelta(i8),
    /// 1000ths of a percent: 100000 is single spacing.
    LineSpacingPct(u32),
    SpaceBeforePt(f32),
    SpaceAfterPt(f32),
    /// `t`, `ctr` or `b`.
    VerticalAlign(String),
    /// `horz`, `vert`, `vert270` or `eaVert`.
    TextDirection(String),
    /// `none`, `norm` (shrink text on overflow) or `shape` (resize the shape).
    Autofit(String),
    /// Left, right, top and bottom insets in points.
    MarginsPt([f32; 4]),
    /// Drops direct bold, italic, underline, strike, baseline, color,
    /// highlight and size; text and links stay.
    ClearFormatting,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ShapeFormatPatch {
    Fill(FillSpec),
    Outline(FillSpec),
    Width(i64),
    /// `solid`, `dash`, `dot`, `dashDot`, `lgDash`, `lgDashDot`, `sysDash` or `sysDot`.
    Dash(String),
    /// `none`, `triangle`, `stealth`, `diamond`, `oval` or `arrow`.
    HeadEnd(String),
    TailEnd(String),
    /// 0 is clear and 1 opaque. Pictures fade as a whole, shapes fade their fill.
    Opacity(f32),
    Shadow(bool),
    Glow(bool),
    /// Position, size and rotation locks.
    Lock(bool),
    /// From, to and the angle in degrees.
    GradientFill([u8; 3], [u8; 3], i32),
    /// A preset geometry of [popovers::SHAPE_GALLERY].
    Preset(String),
}

/// Table-wide flags apply to the table; cell patches and sizes apply to
/// `ui.table_selection`, else `ui.table_cell`, else every cell.
#[derive(Clone, Debug, PartialEq)]
pub enum TableFormatPatch {
    CellFill(FillSpec),
    /// None removes the borders.
    BorderColor(Option<[u8; 3]>),
    BorderWidth(i64),
    /// A table style GUID such as [popovers::table_style_presets] lists.
    StyleId(String),
    HeaderRow(bool),
    BandRows(bool),
    FirstCol(bool),
    LastCol(bool),
    RowHeightEmu(i64),
    ColWidthEmu(i64),
    /// `t`, `ctr` or `b`.
    CellValign(String),
}

fn anchor(v: &str) -> TextAnchor {
    match v {
        "ctr" => TextAnchor::Center,
        "b" => TextAnchor::Bottom,
        _ => TextAnchor::Top,
    }
}

fn anchor_name(a: Option<&TextAnchor>) -> &'static str {
    match a {
        Some(TextAnchor::Center) => "ctr",
        Some(TextAnchor::Bottom) => "b",
        _ => "t",
    }
}

fn pt_emu(pt: f32) -> i64 {
    (f64::from(pt) * 12700.).round() as i64
}

fn points(v: f32) -> bool {
    v.is_finite() && (0. ..=MAX_PT).contains(&v)
}

fn check_text(patch: &TextFormatPatch) -> Result<()> {
    use TextFormatPatch::*;
    match patch {
        Size(n) => ensure!((100..=400_000).contains(n), "Font size must be 1–4000 pt"),
        LineSpacingPct(v) => ensure!(
            (10_000..=1_000_000).contains(v),
            "Line spacing must be 0.1–10 lines"
        ),
        SpaceBeforePt(v) | SpaceAfterPt(v) => ensure!(points(*v), "Spacing must be 0–1584 pt"),
        MarginsPt(m) => ensure!(m.iter().all(|v| points(*v)), "Margins must be 0–1584 pt"),
        VerticalAlign(v) => ensure!(ANCHORS.contains(&v.as_str()), "Unknown alignment {v}"),
        TextDirection(v) => ensure!(DIRECTIONS.contains(&v.as_str()), "Unknown direction {v}"),
        Autofit(v) => ensure!(AUTOFITS.contains(&v.as_str()), "Unknown autofit {v}"),
        _ => {}
    }
    Ok(())
}

/// Applies a body or paragraph patch; false for run patches.
fn patch_layout(body: &mut TextBody, patch: &TextFormatPatch, a: usize, b: usize) -> bool {
    use TextFormatPatch::*;
    let props = &mut body.props;
    match patch {
        VerticalAlign(v) => props.anchor = Some(anchor(v)),
        TextDirection(v) => props.vertical = Some(v.clone()),
        Autofit(v) => {
            props.autofit = Some(match v.as_str() {
                "norm" => AutofitMode::Normal {
                    font_scale_pct: 100_000,
                    ln_spc_reduction_pct: 0,
                },
                "shape" => AutofitMode::Shape,
                _ => AutofitMode::None,
            })
        }
        MarginsPt([l, r, t, b]) => {
            props.left_inset = Some(pt_emu(*l));
            props.right_inset = Some(pt_emu(*r));
            props.top_inset = Some(pt_emu(*t));
            props.bottom_inset = Some(pt_emu(*b));
        }
        Align(_) | Bullets(_) | Numbering(_) | IndentDelta(_) | LineSpacingPct(_)
        | SpaceBeforePt(_) | SpaceAfterPt(_) => {
            for p in body.paragraphs.iter_mut().take(b + 1).skip(a) {
                let s = &mut p.style;
                match patch {
                    Align(v) => s.align = Some(v.clone()),
                    Bullets(on) => {
                        s.bullet = Some(if *on {
                            BulletSpec::Char("•".into())
                        } else {
                            BulletSpec::None
                        })
                    }
                    Numbering(on) => {
                        s.bullet = Some(if *on {
                            BulletSpec::AutoNum {
                                scheme: "arabicPeriod".into(),
                                start_at: 1,
                            }
                        } else {
                            BulletSpec::None
                        })
                    }
                    IndentDelta(d) => {
                        p.level = (i16::from(p.level) + i16::from(*d)).clamp(0, 8) as u8
                    }
                    LineSpacingPct(v) => s.line_spacing = Some(TextSpacing::Percent(*v as i32)),
                    SpaceBeforePt(v) => {
                        s.space_before = Some(TextSpacing::Points((v * 100.).round() as i32))
                    }
                    SpaceAfterPt(v) => {
                        s.space_after = Some(TextSpacing::Points((v * 100.).round() as i32))
                    }
                    _ => {}
                }
            }
        }
        _ => return false,
    }
    true
}

fn patch_body(body: &mut TextBody, patch: &TextFormatPatch, range: Option<(usize, usize)>) {
    use TextFormatPatch::*;
    if body.paragraphs.is_empty() {
        body.paragraphs.push(Default::default());
    }
    let last = body.paragraphs.len() - 1;
    let ((a, left), (b, right)) = range
        .filter(|(a, b)| a != b)
        .map(|(a, b)| {
            (
                canvas_edit::paragraph_at(body, a.min(b)),
                canvas_edit::paragraph_at(body, a.max(b)),
            )
        })
        .unwrap_or(((0, 0), (last, usize::MAX)));
    if patch_layout(body, patch, a, b) {
        return;
    }
    for (i, p) in body.paragraphs.iter_mut().enumerate().take(b + 1).skip(a) {
        if p.runs.is_empty() {
            p.runs.push(Default::default());
        }
        let tail = if i == b && right != usize::MAX {
            canvas_edit::split_runs(p, right)
        } else {
            vec![]
        };
        let mut middle = canvas_edit::split_runs(p, if i == a { left } else { 0 });
        for run in &mut middle {
            let s = &mut run.style;
            match patch {
                Font(name) => {
                    s.latin = Some(name.clone());
                    s.ea = s.latin.clone();
                    s.cs = s.latin.clone();
                }
                Size(n) => s.size_100pt = Some(*n),
                Bold(on) => s.bold = Some(*on),
                Italic(on) => s.italic = Some(*on),
                Underline(on) => s.underline = Some(if *on { "sng" } else { "none" }.into()),
                Strikethrough(on) => {
                    s.strike = Some(if *on { "sngStrike" } else { "noStrike" }.into())
                }
                Subscript(on) => s.baseline_pct = on.then_some(-25_000),
                Superscript(on) => s.baseline_pct = on.then_some(30_000),
                Color(rgb) => s.fill = rgb.map(super::solid),
                ClearFormatting => {
                    s.bold = None;
                    s.italic = None;
                    s.underline = None;
                    s.strike = None;
                    s.baseline_pct = None;
                    s.fill = None;
                    s.highlight = None;
                    s.size_100pt = None;
                }
                _ => {}
            }
        }
        p.runs.extend(middle);
        p.runs.extend(tail);
    }
}

fn remember(app: &mut StudioApp, fill: &FillSpec) {
    if let FillSpec::Solid(ColorSpec::Srgb(rgb, _)) = fill {
        popovers::record_recent_color(app, *rgb);
    }
}

/// Whether a table patch reaches cell (i, j) of table `shape_id`.
fn targets_cell(app: &StudioApp, shape_id: u32, i: usize, j: usize) -> bool {
    match app.ui.table_selection.filter(|s| s.0 == shape_id) {
        Some((_, a, b)) => {
            (a.0.min(b.0)..=a.0.max(b.0)).contains(&i) && (a.1.min(b.1)..=a.1.max(b.1)).contains(&j)
        }
        None => app.ui.table_cell.is_none_or(|key| key == (shape_id, i, j)),
    }
}

fn text_edits(
    app: &StudioApp,
    slide_id: u32,
    shape: ShapeNode,
    patch: &TextFormatPatch,
    out: &mut Vec<PptxEdit>,
) {
    let shape_id = shape.id;
    match shape.kind {
        ShapeKind::Shape { text, .. } => {
            let mut text = *text.unwrap_or_default();
            patch_body(&mut text, patch, None);
            out.push(PptxEdit::SetText {
                slide_id,
                shape_id,
                text,
            });
        }
        ShapeKind::GraphicFrame(GraphicFrameKind::Table(mut table)) => {
            for (i, row) in table.rows.iter_mut().enumerate() {
                for (j, cell) in row.cells.iter_mut().enumerate() {
                    if !cell.h_merge && !cell.v_merge && targets_cell(app, shape_id, i, j) {
                        patch_body(&mut cell.text, patch, None);
                    }
                }
            }
            out.push(PptxEdit::SetTable {
                slide_id,
                shape_id: Some(shape_id),
                xfrm: None,
                table,
            });
        }
        ShapeKind::Group { children, .. } => {
            for child in children {
                text_edits(app, slide_id, child, patch, out);
            }
        }
        _ => {}
    }
}

pub fn apply_text_format(app: &mut StudioApp, patch: TextFormatPatch) -> Result<()> {
    check_text(&patch)?;
    if let TextFormatPatch::Color(Some(rgb)) = patch {
        popovers::record_recent_color(app, rgb);
    }
    if let Some(draft) = &app.manip.text_draft {
        let range = draft.selection;
        return canvas_edit::update_working(app, |body| patch_body(body, &patch, range));
    }
    let slide_id = app.ui.selected_slide_id;
    let ids = selection(app);
    let mut edits = vec![];
    for shape in app
        .session
        .deck()
        .shapes(slide_id)?
        .into_iter()
        .filter(|s| ids.contains(&s.id))
    {
        text_edits(app, slide_id, shape, &patch, &mut edits);
    }
    ensure!(!edits.is_empty(), "Select a shape with text");
    apply(app, &edits, ids)
}

fn check_shape(patch: &ShapeFormatPatch) -> Result<()> {
    use ShapeFormatPatch::*;
    match patch {
        Width(w) => ensure!(
            (0..=pt_emu(MAX_PT)).contains(w),
            "Line width must be 0–1584 pt"
        ),
        Dash(d) => ensure!(DASHES.contains(&d.as_str()), "Unknown dash style {d}"),
        HeadEnd(k) | TailEnd(k) => {
            ensure!(LINE_ENDS.contains(&k.as_str()), "Unknown arrowhead {k}")
        }
        Opacity(v) => ensure!((0. ..=1.).contains(v), "Opacity must be between 0 and 1"),
        Preset(p) => ensure!(
            popovers::SHAPE_GALLERY
                .iter()
                .any(|i| !i.is_connector && i.preset == p),
            "Unknown shape {p}"
        ),
        _ => {}
    }
    Ok(())
}

fn color_transforms(c: &mut ColorSpec) -> &mut Vec<ColorTransform> {
    match c {
        ColorSpec::Srgb(_, t)
        | ColorSpec::Scheme(_, t)
        | ColorSpec::Sys(_, _, t)
        | ColorSpec::Preset(_, t)
        | ColorSpec::Hsl(_, _, _, t)
        | ColorSpec::ScRgb(_, _, _, t) => t,
    }
}

fn fill_colors(fill: &mut FillSpec) -> Vec<&mut ColorSpec> {
    match fill {
        FillSpec::Solid(c) => vec![c],
        FillSpec::Gradient { stops, .. } => stops.iter_mut().map(|(_, c)| c).collect(),
        _ => vec![],
    }
}

/// A shape fill fades its colors; a missing fill becomes the accent first.
fn set_alpha(fill: &mut FillSpec, opacity: f32) {
    if !matches!(fill, FillSpec::Solid(_) | FillSpec::Gradient { .. }) {
        *fill = super::accent();
    }
    let alpha = (opacity < 1.).then(|| ColorTransform::Alpha((opacity * 100_000.).round() as i32));
    for c in fill_colors(fill) {
        let t = color_transforms(c);
        t.retain(|x| !matches!(x, ColorTransform::Alpha(_)));
        t.extend(alpha);
    }
}

fn opacity_of(fill: Option<&FillSpec>) -> f32 {
    let mut fill = fill.cloned().unwrap_or_default();
    let alpha = fill_colors(&mut fill).into_iter().next().and_then(|c| {
        color_transforms(c).iter().find_map(|t| match t {
            ColorTransform::Alpha(a) => Some(*a),
            _ => None,
        })
    });
    alpha.map_or(1., |a| a as f32 / 100_000.)
}

fn shadow() -> ShadowSpec {
    ShadowSpec {
        color: ColorSpec::Srgb([0, 0, 0], vec![ColorTransform::Alpha(40_000)]),
        blur_emu: 50_800,
        distance_emu: 38_100,
        direction_60k: 2_700_000,
    }
}

fn glow() -> GlowSpec {
    GlowSpec {
        color: ColorSpec::Srgb([68, 114, 196], vec![ColorTransform::Alpha(60_000)]),
        radius_emu: 101_600,
    }
}

fn patch_line(line: &mut Option<Box<LineSpec>>, patch: &ShapeFormatPatch) {
    use ShapeFormatPatch::*;
    let l = line.get_or_insert_default();
    let end = |kind: &String| {
        Some(LineEndSpec {
            kind: kind.clone(),
            width: None,
            length: None,
        })
    };
    match patch {
        Outline(f) => l.fill = f.clone(),
        Width(w) => {
            l.width_emu = Some(*w);
            if matches!(l.fill, FillSpec::None | FillSpec::Inherit) {
                l.fill = super::accent();
            }
        }
        Dash(d) => l.dash = Some(d.clone()),
        HeadEnd(k) => l.head = end(k),
        TailEnd(k) => l.tail = end(k),
        _ => {}
    }
}

/// Edits for one shape; groups pass the patch to their children.
fn shape_edits(
    slide_id: u32,
    mut shape: ShapeNode,
    patch: &ShapeFormatPatch,
    out: &mut Vec<PptxEdit>,
) {
    use ShapeFormatPatch::*;
    let connector = match &mut shape.kind {
        ShapeKind::Group { children, .. } => {
            for child in std::mem::take(children) {
                shape_edits(slide_id, child, patch, out);
            }
            return;
        }
        ShapeKind::Shape {
            geom,
            fill,
            line,
            effects,
            ..
        } => {
            match patch {
                Fill(f) => fill.clone_from(f),
                GradientFill(from, to, angle) => {
                    *fill = popovers::gradient_fill(*from, *to, *angle)
                }
                Opacity(v) => set_alpha(fill, *v),
                Shadow(on) => effects.outer_shadow = on.then(shadow),
                Glow(on) => effects.glow = on.then(glow),
                Preset(name) => {
                    *geom = Some(ShapeGeom::Preset {
                        name: name.clone(),
                        av_lst: vec![],
                    })
                }
                _ => patch_line(line, patch),
            }
            false
        }
        ShapeKind::Connector { line, .. } => {
            if !matches!(
                patch,
                Outline(_) | Width(_) | Dash(_) | HeadEnd(_) | TailEnd(_)
            ) {
                return;
            }
            patch_line(line, patch);
            true
        }
        ShapeKind::Picture { effects, .. } => {
            let Opacity(v) = patch else { return };
            let mut effects = effects.clone();
            effects.alpha_mod_fix = (*v < 1.).then(|| (v * 100_000.).round() as i32);
            out.push(PptxEdit::UpdatePicture {
                slide_id,
                shape_id: shape.id,
                bytes: None,
                svg_bytes: None,
                crop: None,
                alt_title: None,
                alt_desc: None,
                effects: Some(effects),
            });
            return;
        }
        _ => return,
    };
    let shape = Box::new(shape);
    out.push(if connector {
        PptxEdit::UpdateConnector { slide_id, shape }
    } else {
        PptxEdit::UpdateShape { slide_id, shape }
    });
}

pub fn apply_shape_format(app: &mut StudioApp, patch: ShapeFormatPatch) -> Result<()> {
    use ShapeFormatPatch::*;
    check_shape(&patch)?;
    if app.manip.text_draft.is_some() {
        canvas_edit::finish_text(app, true)?;
    }
    if let Fill(f) | Outline(f) = &patch {
        remember(app, f);
    }
    let slide_id = app.ui.selected_slide_id;
    let ids = selection(app);
    let mut edits = vec![];
    for shape in app
        .session
        .deck()
        .shapes(slide_id)?
        .into_iter()
        .filter(|s| ids.contains(&s.id))
    {
        if let Lock(on) = patch {
            let mut lock = shape.locks;
            (lock.no_move, lock.no_resize, lock.no_rot) = (on, on, on);
            edits.push(PptxEdit::SetShapeLock {
                slide_id,
                shape_id: shape.id,
                lock,
            });
        } else {
            shape_edits(slide_id, shape, &patch, &mut edits);
        }
    }
    ensure!(!edits.is_empty(), "Select a shape");
    apply(app, &edits, ids)
}

fn check_table(patch: &TableFormatPatch) -> Result<()> {
    use TableFormatPatch::*;
    let size = |v: &i64| (1..=pt_emu(4032.)).contains(v);
    match patch {
        BorderWidth(w) => ensure!(
            (0..=pt_emu(MAX_PT)).contains(w),
            "Border width must be 0–1584 pt"
        ),
        StyleId(s) => ensure!(
            s.starts_with('{') && s.ends_with('}'),
            "Unknown table style {s}"
        ),
        RowHeightEmu(v) | ColWidthEmu(v) => ensure!(size(v), "Sizes must be 0–4032 pt"),
        CellValign(v) => ensure!(ANCHORS.contains(&v.as_str()), "Unknown alignment {v}"),
        _ => {}
    }
    Ok(())
}

fn patch_cell(cell: &mut TableCell, patch: &TableFormatPatch) {
    use TableFormatPatch::*;
    match patch {
        CellFill(f) => cell.fill = f.clone(),
        BorderColor(rgb) => {
            for key in BORDERS {
                let l = cell.borders.entry(key.into()).or_default();
                l.fill = rgb.map_or(FillSpec::None, super::solid);
                if rgb.is_some() && l.width_emu.is_none() {
                    l.width_emu = Some(12_700);
                }
            }
        }
        BorderWidth(w) => {
            for key in BORDERS {
                let l = cell.borders.entry(key.into()).or_default();
                l.width_emu = Some(*w);
                if matches!(l.fill, FillSpec::None | FillSpec::Inherit) {
                    l.fill = super::solid([0, 0, 0]);
                }
            }
        }
        CellValign(v) => cell.anchor = Some(anchor(v)),
        _ => {}
    }
}

/// Rows and columns a table patch reaches, as inclusive ranges.
fn table_range(app: &StudioApp, id: u32, table: &TableData) -> [(usize, usize); 2] {
    let last = (table.rows.len() - 1, table.cols_emu.len() - 1);
    let (a, b) = match (app.ui.table_selection, app.ui.table_cell) {
        (Some((t, a, b)), _) if t == id => (a, b),
        (_, Some((t, r, c))) if t == id => ((r, c), (r, c)),
        _ => ((0, 0), last),
    };
    let rows = (a.0.min(b.0).min(last.0), a.0.max(b.0).min(last.0));
    let cols = (a.1.min(b.1).min(last.1), a.1.max(b.1).min(last.1));
    [rows, cols]
}

pub fn apply_table_format(app: &mut StudioApp, patch: TableFormatPatch) -> Result<()> {
    use TableFormatPatch::*;
    check_table(&patch)?;
    if app.manip.text_draft.is_some() {
        canvas_edit::finish_text(app, true)?;
    }
    let slide_id = app.ui.selected_slide_id;
    let id = app
        .ui
        .selected_shape_id
        .or(app.ui.table_cell.map(|c| c.0))
        .context("Select a table")?;
    let shape = super::selected_shape(app.session.deck().shapes(slide_id)?, id);
    let Some(ShapeKind::GraphicFrame(GraphicFrameKind::Table(mut table))) = shape.map(|s| s.kind)
    else {
        bail!("Select a table")
    };
    ensure!(
        !table.rows.is_empty() && !table.cols_emu.is_empty(),
        "The table has no cells"
    );
    let [rows, cols] = table_range(app, id, &table);
    match &patch {
        StyleId(s) => {
            table.style_id = Some(s.clone());
            // Direct cell fills would hide the style.
            for cell in table.rows.iter_mut().flat_map(|r| &mut r.cells) {
                cell.fill = FillSpec::Inherit;
            }
        }
        HeaderRow(on) => table.first_row = *on,
        BandRows(on) => table.band_row = *on,
        FirstCol(on) => table.first_col = *on,
        LastCol(on) => table.last_col = *on,
        RowHeightEmu(h) => table.rows[rows.0..=rows.1]
            .iter_mut()
            .for_each(|r| r.height_emu = *h),
        ColWidthEmu(w) => table.cols_emu[cols.0..=cols.1].fill(*w),
        _ => {
            for row in &mut table.rows[rows.0..=rows.1] {
                for cell in row.cells.iter_mut().take(cols.1 + 1).skip(cols.0) {
                    patch_cell(cell, &patch);
                }
            }
        }
    }
    if let CellFill(f) = &patch {
        remember(app, f);
    }
    let edit = PptxEdit::SetTable {
        slide_id,
        shape_id: Some(id),
        xfrm: None,
        table,
    };
    apply(app, &[edit], selection(app))
}

fn set_alt(app: &mut StudioApp, title: bool, value: &str) -> Result<()> {
    let slide_id = app.ui.selected_slide_id;
    let id = app.ui.selected_shape_id.context("Select a shape")?;
    let mut shape = super::selected_shape(app.session.deck().shapes(slide_id)?, id)
        .context("Select a shape")?;
    let text = Some(value.to_owned()).filter(|v| !v.is_empty());
    let edit = match &shape.kind {
        ShapeKind::Picture { .. } => PptxEdit::UpdatePicture {
            slide_id,
            shape_id: id,
            bytes: None,
            svg_bytes: None,
            crop: None,
            alt_title: title.then(|| value.to_owned()),
            alt_desc: (!title).then(|| value.to_owned()),
            effects: None,
        },
        ShapeKind::Shape { .. } | ShapeKind::Connector { .. } => {
            let connector = matches!(shape.kind, ShapeKind::Connector { .. });
            if title {
                shape.alt_title = text;
            } else {
                shape.alt_desc = text;
            }
            let shape = Box::new(shape);
            if connector {
                PptxEdit::UpdateConnector { slide_id, shape }
            } else {
                PptxEdit::UpdateShape { slide_id, shape }
            }
        }
        _ => bail!("Alt text of this object is not editable here"),
    };
    apply(app, &[edit], selection(app))
}

fn picture_effects(
    app: &mut StudioApp,
    f: impl FnOnce(&mut bitefoundry_pptx::PictureEffects),
) -> Result<()> {
    let slide_id = app.ui.selected_slide_id;
    let id = app.ui.selected_shape_id.context("Select a picture")?;
    let shape = super::selected_shape(app.session.deck().shapes(slide_id)?, id);
    let Some(ShapeKind::Picture { mut effects, .. }) = shape.map(|s| s.kind) else {
        bail!("Select a picture")
    };
    f(&mut effects);
    let edit = PptxEdit::UpdatePicture {
        slide_id,
        shape_id: id,
        bytes: None,
        svg_bytes: None,
        crop: None,
        alt_title: None,
        alt_desc: None,
        effects: Some(effects),
    };
    apply(app, &[edit], selection(app))
}

/// Values a drawer row edits in place.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Field {
    FontSize,
    TextColor,
    Fill,
    Outline,
    CellFill,
    AltTitle,
    AltDesc,
    RowHeight,
    ColWidth,
}

fn commit(app: &mut StudioApp, field: Field, draft: &str) -> Result<()> {
    use Field::*;
    let s = draft.trim();
    let number = || -> Result<f32> {
        let v: f32 = s
            .trim_end_matches("pt")
            .trim()
            .parse()
            .with_context(|| format!("\"{s}\" is not a number"))?;
        ensure!(
            v.is_finite() && v > 0. && v <= 4032.,
            "\"{s}\" is out of range"
        );
        Ok(v)
    };
    let color = || parse_hex(s).with_context(|| format!("\"{s}\" is not a #RRGGBB color"));
    match field {
        FontSize => apply_text_format(
            app,
            TextFormatPatch::Size((number()? * 100.).round() as u32),
        ),
        TextColor => apply_text_format(app, TextFormatPatch::Color(Some(color()?))),
        Fill => apply_shape_format(app, ShapeFormatPatch::Fill(super::solid(color()?))),
        Outline => apply_shape_format(app, ShapeFormatPatch::Outline(super::solid(color()?))),
        CellFill => apply_table_format(app, TableFormatPatch::CellFill(super::solid(color()?))),
        RowHeight => apply_table_format(app, TableFormatPatch::RowHeightEmu(pt_emu(number()?))),
        ColWidth => apply_table_format(app, TableFormatPatch::ColWidthEmu(pt_emu(number()?))),
        AltTitle | AltDesc => set_alt(app, field == AltTitle, s),
    }
}

#[derive(Clone)]
enum Command {
    Heading,
    Close,
    Text(TextFormatPatch),
    Shape(ShapeFormatPatch),
    Table(TableFormatPatch),
    Geometry,
    Arrange(ActionId),
    /// Ribbon commands and pickers.
    Action(ActionId),
    /// Structured dialogs of [popovers::open_dialog].
    Dialog(ActionId),
    Grayscale(bool),
    Legend(&'static str),
    DataLabels(bool),
    /// Plays the audio or video of this shape in the system's player.
    Play(u32),
    /// Starts editing the value in place.
    Edit(Field, String),
}

struct Item {
    label: String,
    action: Command,
    active: bool,
    swatch: Option<[u8; 3]>,
    /// What Left and Right do.
    step: Option<Box<[Command; 2]>>,
}
fn button(label: impl Into<String>, action: Command, active: bool) -> Item {
    Item {
        label: label.into(),
        action,
        active,
        swatch: None,
        step: None,
    }
}
/// A value that Enter or a click advances and Left and Right step.
fn stepper(label: impl Into<String>, [prev, next]: [Command; 2]) -> Item {
    Item {
        step: Some(Box::new([prev, next.clone()])),
        ..button(label, next, false)
    }
}
fn palette(current: Option<&FillSpec>, command: impl Fn([u8; 3]) -> Command) -> Vec<Item> {
    COLORS
        .into_iter()
        .map(|rgb| Item {
            swatch: Some(rgb),
            ..button(
                String::new(),
                command(rgb),
                current == Some(&super::solid(rgb)),
            )
        })
        .collect()
}
fn heading(text: &str) -> Vec<Item> {
    vec![button(text, Command::Heading, false)]
}

/// The neighbor of `current` in `list`, wrapping; an unknown value steps to an end.
fn cycle<T: PartialEq + Clone>(list: &[T], current: &T, delta: isize) -> T {
    let n = list.len() as isize;
    let at = list
        .iter()
        .position(|v| v == current)
        .map_or(if delta > 0 { -1 } else { 0 }, |i| i as isize);
    list[(at + delta).rem_euclid(n) as usize].clone()
}

fn hex(fill: Option<&FillSpec>) -> String {
    match fill {
        Some(FillSpec::Solid(ColorSpec::Srgb([r, g, b], _))) => format!("#{r:02X}{g:02X}{b:02X}"),
        _ => "#".into(),
    }
}

fn fields(view: &StudioFrameView<'_>) -> Vec<Vec<Item>> {
    let ko = view.ui.ko;
    let t = |en: &'static str, kr: &'static str| if ko { kr } else { en };
    let shape = (view.ui.selected_shape_id).and_then(|id| super::canvas_edit::view_shape(view, id));
    let title = match shape.as_ref().map(|s| &s.kind) {
        None if view.manip.text_draft.is_none() => t("Format Slide", "슬라이드 서식"),
        Some(ShapeKind::Picture { .. }) => t("Format Picture", "그림 서식"),
        Some(ShapeKind::Connector { .. }) => t("Format Line", "선 서식"),
        Some(ShapeKind::Group { .. }) => t("Format Group", "그룹 서식"),
        Some(ShapeKind::GraphicFrame(GraphicFrameKind::Table(_))) => t("Format Table", "표 서식"),
        Some(ShapeKind::GraphicFrame(GraphicFrameKind::Chart(_))) => t("Format Chart", "차트 서식"),
        _ => t("Format Shape", "도형 서식"),
    };
    let mut rows = vec![vec![button(format!("{title}   ×"), Command::Close, true)]];
    let Some(shape) = shape else {
        if view.manip.text_draft.is_some() {
            text_rows(view, &mut rows, None);
        } else {
            slide_rows(ko, &mut rows);
        }
        return rows;
    };
    match &shape.kind {
        ShapeKind::Shape {
            text,
            fill,
            line,
            effects,
            geom,
        } => {
            text_rows(view, &mut rows, text.as_deref());
            fill_rows(ko, &mut rows, fill, line.as_deref());
            let preset = match geom {
                Some(ShapeGeom::Preset { name, .. }) => name.as_str(),
                _ => "rect",
            };
            shape_rows(ko, &mut rows, line.as_deref(), effects, preset);
            alt_row(ko, &mut rows, &shape, false);
        }
        ShapeKind::GraphicFrame(GraphicFrameKind::Table(table)) => {
            let (_, r, c) = view
                .ui
                .table_cell
                .filter(|v| v.0 == shape.id)
                .unwrap_or_default();
            let body = table.rows.get(r).and_then(|r| r.cells.get(c));
            text_rows(view, &mut rows, body.map(|c| &c.text));
            table_rows(ko, &mut rows, table, body, (r, c));
        }
        ShapeKind::Picture { effects, media, .. } => {
            rows.push(heading(t("Picture", "그림")));
            rows.push(vec![
                button(
                    t("Replace…", "바꾸기…"),
                    Command::Dialog(ActionId::ReplacePicture),
                    false,
                ),
                button(
                    t("Crop…", "자르기…"),
                    Command::Dialog(ActionId::CropPicture),
                    false,
                ),
            ]);
            let opacity = effects.alpha_mod_fix.map_or(1., |a| a as f32 / 100_000.);
            let step =
                |d| Command::Shape(ShapeFormatPatch::Opacity(cycle(&OPACITIES, &opacity, d)));
            rows.push(vec![
                button(
                    t("Grayscale", "회색조"),
                    Command::Grayscale(!effects.grayscale),
                    effects.grayscale,
                ),
                stepper(
                    format!("{}% ›", (opacity * 100.).round()),
                    [step(-1), step(1)],
                ),
            ]);
            if let Some(m) = media {
                let kind = match m.kind {
                    MediaKind::Audio => t("Audio", "오디오"),
                    MediaKind::Video => t("Video", "비디오"),
                };
                rows.push(heading(&format!("{} · {kind}", t("Media", "미디어"))));
                let part = m
                    .media_part_path
                    .as_deref()
                    .unwrap_or(t("Linked", "연결됨"));
                let mime = m.mime.as_deref().unwrap_or("?");
                rows.push(heading(&format!("{part} · {mime}")));
                rows.push(vec![button(
                    t("Play in OS player", "시스템 플레이어로 재생"),
                    Command::Play(shape.id),
                    false,
                )]);
            }
            alt_row(ko, &mut rows, &shape, true);
        }
        ShapeKind::GraphicFrame(GraphicFrameKind::Chart(chart)) => {
            let name = chart.title.as_deref().unwrap_or_default();
            rows.push(heading(&format!("{:?} · {name}", chart.kind)));
            rows.push(vec![button(
                t("Edit data…", "데이터 편집…"),
                Command::Dialog(ActionId::EditChartData),
                false,
            )]);
            let legend = chart
                .legend
                .as_ref()
                .filter(|l| !l.delete)
                .map_or("", |l| l.position.as_deref().unwrap_or("r"));
            let at = LEGENDS.iter().position(|l| *l == legend).unwrap_or(0);
            let step = |d| Command::Legend(cycle(&LEGENDS, &LEGENDS[at], d));
            let names = [
                t("Right", "오른쪽"),
                t("Bottom", "아래"),
                t("Top", "위"),
                t("Left", "왼쪽"),
                t("None", "없음"),
            ];
            let labels = chart
                .data_labels
                .as_ref()
                .is_some_and(|d| !d.delete && d.show_value);
            rows.push(vec![
                stepper(
                    format!("{} {} ›", t("Legend", "범례"), names[at]),
                    [step(-1), step(1)],
                ),
                button(
                    t("Data labels", "데이터 레이블"),
                    Command::DataLabels(!labels),
                    labels,
                ),
            ]);
        }
        ShapeKind::Connector { line, .. } => {
            let line = line.as_deref();
            rows.push(vec![
                button(t("Line color", "선 색"), Command::Heading, false),
                button(
                    t("None", "없음"),
                    Command::Shape(ShapeFormatPatch::Outline(FillSpec::None)),
                    line.is_some_and(|l| l.fill == FillSpec::None),
                ),
            ]);
            rows.push(palette(line.map(|l| &l.fill), |rgb| {
                Command::Shape(ShapeFormatPatch::Outline(super::solid(rgb)))
            }));
            line_rows(ko, &mut rows, line, true);
            alt_row(ko, &mut rows, &shape, false);
        }
        ShapeKind::Group { children, .. } => {
            fill_rows(ko, &mut rows, &FillSpec::Inherit, None);
            let size = children
                .iter()
                .find_map(|c| match &c.kind {
                    ShapeKind::Shape {
                        text: Some(body), ..
                    } => body
                        .paragraphs
                        .iter()
                        .flat_map(|p| &p.runs)
                        .find_map(|r| r.style.size_100pt),
                    _ => None,
                })
                .unwrap_or(1800);
            let size_at = |d: i32| {
                Command::Text(TextFormatPatch::Size(
                    (size as i32 + d).clamp(100, 400_000) as u32
                ))
            };
            rows.push(vec![
                button("A−", size_at(-100), false),
                button("A+", size_at(100), false),
                button(
                    t("Ungroup", "그룹 해제"),
                    Command::Action(ActionId::UngroupShapes),
                    false,
                ),
            ]);
        }
        _ => {}
    }
    position_rows(ko, &mut rows, &shape);
    rows
}

fn slide_rows(ko: bool, rows: &mut Vec<Vec<Item>>) {
    let t = |en: &'static str, kr: &'static str| if ko { kr } else { en };
    rows.push(heading(t("Slide", "슬라이드")));
    for (en, kr, action) in [
        ("Background…", "배경…", ActionId::FormatBackground),
        ("Slide size…", "슬라이드 크기…", ActionId::SlideSize),
        ("Header & footer…", "머리글/바닥글…", ActionId::HeaderFooter),
    ] {
        rows.push(vec![button(t(en, kr), Command::Dialog(action), false)]);
    }
    rows.push(vec![
        button(
            t("Layout ›", "레이아웃 ›"),
            Command::Action(ActionId::LayoutGallery),
            false,
        ),
        button(
            t("Theme ›", "테마 ›"),
            Command::Action(ActionId::ThemeGallery),
            false,
        ),
    ]);
    for (en, kr, action) in [
        (
            "Theme colors & fonts…",
            "테마 색/글꼴…",
            ActionId::EditThemeVariant,
        ),
        ("Transitions ›", "전환 ›", ActionId::ToggleTransitionsDrawer),
    ] {
        rows.push(vec![button(t(en, kr), Command::Action(action), false)]);
    }
}

fn text_rows(view: &StudioFrameView<'_>, rows: &mut Vec<Vec<Item>>, body: Option<&TextBody>) {
    use Command::Text;
    use TextFormatPatch::*;
    let ko = view.ui.ko;
    let t = |en: &'static str, kr: &'static str| if ko { kr } else { en };
    let draft = view.manip.text_draft.as_ref();
    let first = body.and_then(|b| b.paragraphs.first());
    let default = TextStyle::default();
    let p = draft
        .and_then(|d| d.paragraph_styles.first())
        .or_else(|| first.map(|p| &p.style))
        .unwrap_or(&default);
    let style = draft
        .and_then(|d| {
            d.run_boundaries
                .iter()
                .rev()
                .find(|(at, _)| *at <= view.editor.caret)
                .map(|v| &v.1)
        })
        .or_else(|| first.and_then(|p| p.runs.first()).map(|r| &r.style))
        .unwrap_or(p);
    let props = body.map(|b| &b.props);
    rows.push(heading(t("Text", "텍스트")));
    let font = style.latin.as_deref().unwrap_or(FONTS[0]);
    let font_at = |d| Text(Font(cycle(&FONTS, &font, d).into()));
    rows.push(vec![Item {
        step: Some(Box::new([font_at(-1), font_at(1)])),
        ..button(
            format!("{font}  ›"),
            Command::Action(ActionId::FontFamily),
            false,
        )
    }]);
    let size = style.size_100pt.or(p.size_100pt).unwrap_or(1800);
    let size_at = |d: i32| Text(Size((size as i32 + d).clamp(100, 400_000) as u32));
    let pt = size as f32 / 100.;
    rows.push(vec![
        button("−", size_at(-100), false),
        Item {
            step: Some(Box::new([size_at(-100), size_at(100)])),
            ..button(
                format!("{pt} pt"),
                Command::Edit(Field::FontSize, pt.to_string()),
                false,
            )
        },
        button("+", size_at(100), false),
    ]);
    let bold = style.bold.or(p.bold).unwrap_or(false);
    let italic = style.italic.or(p.italic).unwrap_or(false);
    let underline = style.underline.as_deref().is_some_and(|v| v != "none");
    let strike = style.strike.as_deref().is_some_and(|v| v != "noStrike");
    let baseline = style.baseline_pct.unwrap_or(0);
    rows.push(vec![
        button("B", Text(Bold(!bold)), bold),
        button("I", Text(Italic(!italic)), italic),
        button("U", Text(Underline(!underline)), underline),
        button("S", Text(Strikethrough(!strike)), strike),
        button("x₂", Text(Subscript(baseline >= 0)), baseline < 0),
        button("x²", Text(Superscript(baseline <= 0)), baseline > 0),
    ]);
    let bullets = matches!(p.bullet, Some(BulletSpec::Char(_)));
    let numbered = matches!(p.bullet, Some(BulletSpec::AutoNum { .. }));
    rows.push(vec![
        button("• ≡", Text(Bullets(!bullets)), bullets),
        button("1. ≡", Text(Numbering(!numbered)), numbered),
        button("⇤", Text(IndentDelta(-1)), false),
        button("⇥", Text(IndentDelta(1)), false),
    ]);
    let align = p.align.clone().unwrap_or(TextAlign::Left);
    rows.push(
        [
            ("L", TextAlign::Left),
            ("C", TextAlign::Center),
            ("R", TextAlign::Right),
            ("J", TextAlign::Justified),
        ]
        .into_iter()
        .map(|(name, a)| button(name, Text(Align(a.clone())), align == a))
        .collect(),
    );
    let spacing = match p.line_spacing {
        Some(TextSpacing::Percent(v)) => v.max(0) as u32,
        _ => 100_000,
    };
    let space = |s: &Option<TextSpacing>| match s {
        Some(TextSpacing::Points(v)) => *v as f32 / 100.,
        _ => 0.,
    };
    let (before, after) = (space(&p.space_before), space(&p.space_after));
    let line_at = |d| Text(LineSpacingPct(cycle(&LINE_SPACINGS, &spacing, d)));
    let before_at = |d| Text(SpaceBeforePt(cycle(&PARAGRAPH_SPACES, &before, d)));
    let after_at = |d| Text(SpaceAfterPt(cycle(&PARAGRAPH_SPACES, &after, d)));
    rows.push(vec![
        stepper(
            format!("≡ {:.2}×", spacing as f32 / 100_000.),
            [line_at(-1), line_at(1)],
        ),
        stepper(format!("↑ {before} pt"), [before_at(-1), before_at(1)]),
        stepper(format!("↓ {after} pt"), [after_at(-1), after_at(1)]),
    ]);
    let current = anchor_name(props.and_then(|p| p.anchor.as_ref()));
    rows.push(
        ANCHORS
            .into_iter()
            .zip([t("Top", "위"), t("Middle", "가운데"), t("Bottom", "아래")])
            .map(|(a, name)| button(name, Text(VerticalAlign(a.into())), current == a))
            .collect(),
    );
    let direction = props.and_then(|p| p.vertical.as_deref()).unwrap_or("horz");
    let fit = match props.and_then(|p| p.autofit.as_ref()) {
        Some(AutofitMode::Normal { .. }) => "norm",
        Some(AutofitMode::Shape) => "shape",
        _ => "none",
    };
    let inset =
        |v: Option<i64>, default: f32| v.map_or(default, |e| (e as f32 / 1270.).round() / 10.);
    let margins = props.map_or(MARGINS[0], |p| {
        [
            inset(p.left_inset, 7.2),
            inset(p.right_inset, 7.2),
            inset(p.top_inset, 3.6),
            inset(p.bottom_inset, 3.6),
        ]
    });
    let dir_at = |d| Text(TextDirection(cycle(&DIRECTIONS, &direction, d).into()));
    let fit_at = |d| Text(Autofit(cycle(&AUTOFITS, &fit, d).into()));
    let margin_at = |d| Text(MarginsPt(cycle(&MARGINS, &margins, d)));
    let dir_name = match direction {
        "vert" => t("Vertical", "세로"),
        "vert270" => t("Rotate 270°", "270° 회전"),
        "eaVert" => t("Stacked", "세로 쓰기"),
        _ => t("Horizontal", "가로"),
    };
    let fit_name = match fit {
        "norm" => t("Shrink text", "텍스트 축소"),
        "shape" => t("Resize shape", "도형 맞춤"),
        _ => t("No autofit", "맞춤 안 함"),
    };
    rows.push(vec![
        stepper(format!("{dir_name} ›"), [dir_at(-1), dir_at(1)]),
        stepper(format!("{fit_name} ›"), [fit_at(-1), fit_at(1)]),
        stepper(
            format!("{} {}/{} ›", t("Margins", "여백"), margins[0], margins[2]),
            [margin_at(-1), margin_at(1)],
        ),
    ]);
    rows.push(vec![button(
        t("Clear formatting", "서식 지우기"),
        Text(ClearFormatting),
        false,
    )]);
    let color = hex(style.fill.as_ref());
    rows.push(vec![
        button(t("Text color", "글자색"), Command::Heading, false),
        button(color.clone(), Command::Edit(Field::TextColor, color), false),
    ]);
    rows.push(palette(style.fill.as_ref(), |rgb| Text(Color(Some(rgb)))));
}

fn fill_rows(ko: bool, rows: &mut Vec<Vec<Item>>, fill: &FillSpec, line: Option<&LineSpec>) {
    use ShapeFormatPatch::*;
    let t = |en: &'static str, kr: &'static str| if ko { kr } else { en };
    let base = match fill {
        FillSpec::Solid(ColorSpec::Srgb(rgb, _)) => *rgb,
        _ => COLORS[3],
    };
    let gradient = matches!(fill, FillSpec::Gradient { .. });
    let current = Some(fill).filter(|f| **f != FillSpec::Inherit);
    rows.push(vec![
        button(t("Shape · Fill", "도형 · 채우기"), Command::Heading, false),
        button(
            t("None", "없음"),
            Command::Shape(Fill(FillSpec::None)),
            current == Some(&FillSpec::None),
        ),
        button(
            t("Gradient", "그라데이션"),
            Command::Shape(GradientFill(base, [255; 3], 90)),
            gradient,
        ),
    ]);
    rows.push(palette(current, |rgb| {
        Command::Shape(Fill(super::solid(rgb)))
    }));
    let opacity = opacity_of(current);
    let step = |d| Command::Shape(Opacity(cycle(&OPACITIES, &opacity, d)));
    let color = hex(current);
    rows.push(vec![
        stepper(
            format!(
                "{} {}% ›",
                t("Opacity", "불투명도"),
                (opacity * 100.).round()
            ),
            [step(-1), step(1)],
        ),
        button(color.clone(), Command::Edit(Field::Fill, color), false),
    ]);
    let outline = hex(line.map(|l| &l.fill));
    rows.push(vec![
        button(t("Outline", "윤곽선"), Command::Heading, false),
        button(
            t("None", "없음"),
            Command::Shape(Outline(FillSpec::None)),
            line.is_some_and(|l| l.fill == FillSpec::None),
        ),
        button(
            outline.clone(),
            Command::Edit(Field::Outline, outline),
            false,
        ),
    ]);
    rows.push(palette(line.map(|l| &l.fill), |rgb| {
        Command::Shape(Outline(super::solid(rgb)))
    }));
}

/// Widths and dashes; connectors also get arrowheads.
fn line_rows(ko: bool, rows: &mut Vec<Vec<Item>>, line: Option<&LineSpec>, ends: bool) {
    use ShapeFormatPatch::*;
    let t = |en: &'static str, kr: &'static str| if ko { kr } else { en };
    let width = line.and_then(|l| l.width_emu);
    rows.push(
        (1..=3)
            .map(|w| {
                button(
                    format!("{w} pt"),
                    Command::Shape(Width(w * 12700)),
                    width == Some(w * 12700),
                )
            })
            .collect(),
    );
    let dash = line.and_then(|l| l.dash.as_deref()).unwrap_or("solid");
    let dash_at = |d| Command::Shape(Dash(cycle(&DASHES, &dash, d).into()));
    let mut row = vec![stepper(
        format!("{} {dash} ›", t("Dash", "대시")),
        [dash_at(-1), dash_at(1)],
    )];
    if ends {
        let head = line
            .and_then(|l| l.head.as_ref())
            .map_or("none", |e| e.kind.as_str());
        let tail = line
            .and_then(|l| l.tail.as_ref())
            .map_or("none", |e| e.kind.as_str());
        let head_at = |d| Command::Shape(HeadEnd(cycle(&LINE_ENDS, &head, d).into()));
        let tail_at = |d| Command::Shape(TailEnd(cycle(&LINE_ENDS, &tail, d).into()));
        rows.push(row);
        row = vec![
            stepper(
                format!("{} {head} ›", t("Start", "시작")),
                [head_at(-1), head_at(1)],
            ),
            stepper(
                format!("{} {tail} ›", t("End", "끝")),
                [tail_at(-1), tail_at(1)],
            ),
        ];
    }
    rows.push(row);
}

fn shape_rows(
    ko: bool,
    rows: &mut Vec<Vec<Item>>,
    line: Option<&LineSpec>,
    effects: &bitefoundry_pptx::EffectSpec,
    preset: &str,
) {
    use ShapeFormatPatch::*;
    let t = |en: &'static str, kr: &'static str| if ko { kr } else { en };
    line_rows(ko, rows, line, false);
    let shadow = effects.outer_shadow.is_some();
    let glow = effects.glow.is_some();
    rows.last_mut().unwrap().extend([
        button(
            t("Shadow", "그림자"),
            Command::Shape(Shadow(!shadow)),
            shadow,
        ),
        button(t("Glow", "네온"), Command::Shape(Glow(!glow)), glow),
    ]);
    let presets: Vec<_> = popovers::SHAPE_GALLERY
        .iter()
        .filter(|i| !i.is_connector)
        .collect();
    let at = presets.iter().position(|i| i.preset == preset);
    let name = at.map_or(preset, |i| {
        if ko {
            presets[i].label_ko
        } else {
            presets[i].label_en
        }
    });
    let preset_at = |d: isize| {
        let n = presets.len() as isize;
        let i = at.map_or(if d > 0 { 0 } else { n - 1 }, |i| {
            (i as isize + d).rem_euclid(n)
        });
        Command::Shape(Preset(presets[i as usize].preset.into()))
    };
    rows.push(vec![stepper(
        format!("{} {name} ›", t("Shape", "도형")),
        [preset_at(-1), preset_at(1)],
    )]);
}

fn table_rows(
    ko: bool,
    rows: &mut Vec<Vec<Item>>,
    table: &TableData,
    cell: Option<&TableCell>,
    (r, c): (usize, usize),
) {
    use TableFormatPatch::*;
    let t = |en: &'static str, kr: &'static str| if ko { kr } else { en };
    let presets = popovers::table_style_presets();
    let at = presets
        .iter()
        .position(|p| Some(p.0) == table.style_id.as_deref());
    let style_at = |d: isize| {
        let n = presets.len() as isize;
        let i = at.map_or(if d > 0 { 0 } else { n - 1 }, |i| {
            (i as isize + d).rem_euclid(n)
        });
        Command::Table(StyleId(presets[i as usize].0.into()))
    };
    let name = at.map_or(t("Custom", "사용자 지정"), |i| presets[i].1);
    rows.push(heading(t("Table", "표")));
    rows.push(vec![stepper(
        format!("{name} ›"),
        [style_at(-1), style_at(1)],
    )]);
    rows.push(vec![
        button(
            t("Header row", "머리글 행"),
            Command::Table(HeaderRow(!table.first_row)),
            table.first_row,
        ),
        button(
            t("Banded rows", "줄무늬 행"),
            Command::Table(BandRows(!table.band_row)),
            table.band_row,
        ),
    ]);
    rows.push(vec![
        button(
            t("First column", "첫째 열"),
            Command::Table(FirstCol(!table.first_col)),
            table.first_col,
        ),
        button(
            t("Last column", "마지막 열"),
            Command::Table(LastCol(!table.last_col)),
            table.last_col,
        ),
    ]);
    let fill = cell.map(|c| &c.fill);
    let color = hex(fill);
    rows.push(vec![
        button(t("Cell fill", "셀 채우기"), Command::Heading, false),
        button(
            t("None", "없음"),
            Command::Table(CellFill(FillSpec::None)),
            fill == Some(&FillSpec::None),
        ),
        button(color.clone(), Command::Edit(Field::CellFill, color), false),
    ]);
    rows.push(palette(fill, |rgb| {
        Command::Table(CellFill(super::solid(rgb)))
    }));
    let border = cell.and_then(|c| c.borders.get("lnT"));
    rows.push(vec![
        button(t("Borders", "테두리"), Command::Heading, false),
        button(t("None", "없음"), Command::Table(BorderColor(None)), false),
    ]);
    rows.push(palette(border.map(|l| &l.fill), |rgb| {
        Command::Table(BorderColor(Some(rgb)))
    }));
    rows.push(
        [6350, 12700, 28575]
            .into_iter()
            .map(|w| {
                let active = border.and_then(|l| l.width_emu) == Some(w);
                button(
                    format!("{} pt", w as f32 / 12700.),
                    Command::Table(BorderWidth(w)),
                    active,
                )
            })
            .collect(),
    );
    let height = table
        .rows
        .get(r)
        .map_or(0., |r| r.height_emu as f32 / 12700.)
        .round();
    let width = table
        .cols_emu
        .get(c)
        .map_or(0., |w| *w as f32 / 12700.)
        .round();
    rows.push(vec![
        button(
            format!("{} {height} pt", t("Row", "행")),
            Command::Edit(Field::RowHeight, height.to_string()),
            false,
        ),
        button(
            format!("{} {width} pt", t("Column", "열")),
            Command::Edit(Field::ColWidth, width.to_string()),
            false,
        ),
    ]);
    let current = anchor_name(cell.and_then(|c| c.anchor.as_ref()));
    rows.push(
        ANCHORS
            .into_iter()
            .zip([t("Top", "위"), t("Middle", "가운데"), t("Bottom", "아래")])
            .map(|(a, name)| button(name, Command::Table(CellValign(a.into())), current == a))
            .collect(),
    );
    let action = |a: ActionId| button(a.label(ko), Command::Action(a), false);
    rows.push(vec![
        action(ActionId::TableInsertRow),
        action(ActionId::TableDeleteRow),
    ]);
    rows.push(vec![
        action(ActionId::TableInsertCol),
        action(ActionId::TableDeleteCol),
    ]);
    rows.push(vec![
        action(ActionId::TableMergeCells),
        action(ActionId::TableUnmergeCells),
    ]);
}

fn alt_row(ko: bool, rows: &mut Vec<Vec<Item>>, shape: &ShapeNode, title: bool) {
    let t = |en: &'static str, kr: &'static str| if ko { kr } else { en };
    if title {
        let value = shape.alt_title.clone().unwrap_or_default();
        rows.push(vec![button(
            format!("{}: {value}", t("Alt title", "대체 제목")),
            Command::Edit(Field::AltTitle, value),
            false,
        )]);
    }
    let value = shape.alt_desc.clone().unwrap_or_default();
    rows.push(vec![button(
        format!("{}: {value}", t("Alt text", "대체 텍스트")),
        Command::Edit(Field::AltDesc, value),
        false,
    )]);
}

fn position_rows(ko: bool, rows: &mut Vec<Vec<Item>>, shape: &ShapeNode) {
    let Some(x) = transform(shape) else {
        return;
    };
    let t = |en: &'static str, kr: &'static str| if ko { kr } else { en };
    rows.push(heading(t("Position & Arrange · pt", "위치 및 정렬 · pt")));
    let [x, y, w, h, rot] = TransformDraft::from(&x).fields();
    rows.push(vec![button(
        format!("X {x}    Y {y}    {rot}°"),
        Command::Geometry,
        false,
    )]);
    rows.push(vec![button(
        format!("W {w}    H {h}   F4"),
        Command::Geometry,
        false,
    )]);
    for pair in [
        [
            ("Front", ActionId::BringToFront),
            ("Forward", ActionId::BringForward),
        ],
        [
            ("Backward", ActionId::SendBackward),
            ("Back", ActionId::SendToBack),
        ],
    ] {
        rows.push(
            pair.into_iter()
                .map(|(name, a)| {
                    button(
                        if ko { a.label(true) } else { name },
                        Command::Arrange(a),
                        false,
                    )
                })
                .collect(),
        );
    }
    let locked = shape.locks.no_move;
    rows.push(vec![button(
        if locked {
            t("Locked", "잠김")
        } else {
            t("Lock", "잠금")
        },
        Command::Shape(ShapeFormatPatch::Lock(!locked)),
        locked,
    )]);
}

fn invoke(app: &mut StudioApp, action: Command) -> Result<()> {
    match action {
        Command::Text(p) => return apply_text_format(app, p),
        Command::Shape(p) => return apply_shape_format(app, p),
        Command::Table(p) => return apply_table_format(app, p),
        Command::Heading => return Ok(()),
        Command::Edit(_, value) => {
            app.ui.format_editing = true;
            app.ui.format_draft = value;
            return Ok(());
        }
        _ => {}
    }
    if app.manip.text_draft.is_some() {
        canvas_edit::finish_text(app, true)?;
    }
    match action {
        Command::Geometry => popovers::open(app)?,
        Command::Arrange(a) => canvas_edit::perform_action(app, a)?,
        Command::Action(a) => app.perform_action(a),
        Command::Dialog(a) => popovers::open_dialog(app, a)?,
        Command::Grayscale(on) => picture_effects(app, |e| e.grayscale = on)?,
        Command::Legend(pos) => popovers::set_chart_options(app, Some(pos), None)?,
        Command::DataLabels(on) => popovers::set_chart_options(app, None, Some(on))?,
        Command::Play(id) => super::theme_prefs::play_media_shape(app, id)?,
        Command::Close => app.right_drawer = None,
        _ => {}
    }
    Ok(())
}

fn run(app: &mut StudioApp, action: Command) {
    if let Err(e) = invoke(app, action) {
        app.toasts.error(e.to_string());
    }
}

fn area(layout: super::StudioLayout) -> Rect {
    layout.right_drawer_overlay.unwrap_or(layout.right_drawer)
}

/// Rows the drawer shows at once; the last line stays free.
fn visible_rows(area: Rect) -> usize {
    area.height.saturating_sub(1).max(1) as usize
}

/// Focuses item `index` and scrolls its row into view.
fn focus_item(app: &mut StudioApp, index: usize) {
    app.ui.format_focus = index;
    let view = app.frame_view();
    let rows = fields(&view);
    let height = visible_rows(area(view.layout));
    let mut first = 0;
    let row = rows
        .iter()
        .position(|r| {
            first += r.len();
            index < first
        })
        .unwrap_or(0);
    if let Some(d) = app.right_drawer.as_mut() {
        if row < d.scroll {
            d.scroll = row;
        } else if row >= d.scroll + height {
            d.scroll = row + 1 - height;
        }
    }
}

fn move_focus(app: &mut StudioApp, items: &[Item], delta: isize) {
    let focusable: Vec<usize> = (1..items.len())
        .filter(|&i| !matches!(items[i].action, Command::Heading))
        .collect();
    if focusable.is_empty() {
        return;
    }
    let n = focusable.len() as isize;
    let next = match focusable.iter().position(|&i| i == app.ui.format_focus) {
        Some(at) => (at as isize + delta).rem_euclid(n),
        None if delta > 0 => 0,
        None => n - 1,
    };
    focus_item(app, focusable[next as usize]);
}

fn key(app: &mut StudioApp, k: KeyEvent) -> Option<InputOutcome> {
    use KeyCode::*;
    if k.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        return None;
    }
    let focus = app.ui.format_focus;
    if app.ui.format_editing {
        match k.code {
            Esc => {
                app.ui.format_editing = false;
                app.ui.format_draft.clear();
            }
            Enter => {
                app.ui.format_editing = false;
                let draft = std::mem::take(&mut app.ui.format_draft);
                let items = fields(&app.frame_view());
                let item = items.into_iter().flatten().nth(focus);
                if let Some(Command::Edit(field, _)) = item.map(|i| i.action) {
                    if let Err(e) = commit(app, field, &draft) {
                        app.toasts.error(e.to_string());
                    }
                }
            }
            Backspace => {
                app.ui.format_draft.pop();
                app.mark_dirty_preserve_hits(super::geom::DirtySlots::RIGHT_DRAWER);
            }
            Char(c) => {
                app.ui.format_draft.push(c);
                app.mark_dirty_preserve_hits(super::geom::DirtySlots::RIGHT_DRAWER);
            }
            _ => {}
        }
        return Some(InputOutcome::Base);
    }
    let items: Vec<Item> = fields(&app.frame_view()).into_iter().flatten().collect();
    match k.code {
        Esc => app.right_drawer = None,
        Down | Tab => move_focus(app, &items, 1),
        Up | BackTab => move_focus(app, &items, -1),
        Left | Right => {
            let delta = if k.code == Right { 1 } else { -1 };
            match items.get(focus).and_then(|i| i.step.as_deref()) {
                Some([prev, next]) => run(app, if delta > 0 { next } else { prev }.clone()),
                None => move_focus(app, &items, delta),
            }
        }
        Enter | Char(' ') => {
            if let Some(item) = items.get(focus).filter(|_| focus > 0) {
                run(app, item.action.clone());
            }
        }
        _ => return None,
    }
    Some(InputOutcome::Base)
}

pub(super) fn handle_event(app: &mut StudioApp, ev: &Event) -> Option<InputOutcome> {
    if !matches!(
        app.ui.edit_mode,
        EditMode::Normal
            | EditMode::InlineText {
                is_notes: false,
                ..
            }
    ) {
        return None;
    }
    let normal = matches!(app.ui.edit_mode, EditMode::Normal);
    if app.ui.format_editing && !(normal && app.drawer_focus) {
        app.ui.format_editing = false;
        app.ui.format_draft.clear();
    }
    match ev {
        Event::Key(k) if normal && app.drawer_focus => return key(app, *k),
        Event::Key(k) if k.code == KeyCode::Esc && normal => app.right_drawer = None,
        Event::Mouse(m) if area(app.layout).contains((m.column, m.row).into()) => match m.kind {
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let view = app.frame_view();
                let max = fields(&view)
                    .len()
                    .saturating_sub(visible_rows(area(view.layout)));
                let drawer = app.right_drawer.as_mut()?;
                drawer.scroll = if m.kind == MouseEventKind::ScrollDown {
                    (drawer.scroll + 1).min(max)
                } else {
                    drawer.scroll.saturating_sub(1)
                };
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let StudioHit::FormatField(i) = app.hits.hit(m.column, m.row)? else {
                    return None;
                };
                let action = fields(&app.frame_view())
                    .into_iter()
                    .flatten()
                    .nth(i)?
                    .action;
                app.ui.format_editing = false;
                app.ui.format_focus = i;
                run(app, action);
            }
            _ => return None,
        },
        _ => return None,
    }
    Some(InputOutcome::Base)
}

/// `draw` gets each visible item, its hit and whether it has keyboard focus.
fn layout(
    view: &StudioFrameView<'_>,
    area: Rect,
    mut draw: impl FnMut(Rect, StudioHit, &Item, bool),
) {
    let area = area.inner(Margin::new(1, 0));
    let rows = fields(view);
    let height = visible_rows(area);
    let scroll = view
        .right_drawer
        .map_or(0, |d| d.scroll)
        .min(rows.len().saturating_sub(height));
    let mut index = 0;
    let mut y = area.y;
    // Spare lines make button rows taller; the bottom line stays free.
    let mut extra = (height as u16).saturating_sub(rows.len() as u16);
    for (i, row) in rows.iter().enumerate() {
        let taller = extra > 0
            && row
                .iter()
                .any(|item| item.swatch.is_none() && !matches!(item.action, Command::Heading));
        let height_now = 1 + u16::from(taller);
        extra -= u16::from(taller);
        let count = row.len() as u16;
        for (col, item) in row.iter().enumerate() {
            if (scroll..scroll + height).contains(&i) {
                let x = |n: u16| area.x + ((area.width as u32 * n as u32) / count as u32) as u16;
                let l = x(col as u16);
                let w = x(col as u16 + 1) - l;
                if w > 0 {
                    let focused = index > 0 && index == view.ui.format_focus;
                    let hit = match item.action {
                        Command::Play(id) => StudioHit::MediaPlay(id),
                        _ => StudioHit::FormatField(index),
                    };
                    draw(Rect::new(l, y, w, height_now), hit, item, focused);
                }
            }
            index += 1;
        }
        if i >= scroll {
            y = y.saturating_add(height_now);
        }
    }
}

/// The label, or the draft while the item is being edited.
fn shown(view: &StudioFrameView<'_>, item: &Item, focused: bool) -> String {
    if focused && view.ui.format_editing {
        format!("{}|", view.ui.format_draft)
    } else {
        item.label.clone()
    }
}

pub(super) fn paint_pixel(
    view: &StudioFrameView<'_>,
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    let area = area(view.layout);
    ctx.surf.clear(view.palette.chrome_drawer);
    let mut bar = Chrome::new(view, area, ctx, hits);
    bar.register(area, StudioHit::ModalBackdrop);
    layout(view, area, |rect, hit, item, focused| {
        if let Some([r, g, b]) = item.swatch {
            bar.register(rect, hit);
            let [x, y, w, h] = bar.px(rect);
            let tile = [x + 2., y + 2., w - 4., h - 4.];
            bar.ctx.surf.fill_rounded_rect(tile, 3., [r, g, b, 255]);
            if item.active || view.ui.hover == Some(hit) {
                bar.ctx
                    .surf
                    .stroke_rounded_rect(tile, 3., 2., view.palette.accent);
            }
        } else if matches!(item.action, Command::Heading) {
            bar.label(
                rect,
                &item.label,
                view.palette.ink_soft,
                UiFontRole::Secondary,
            );
        } else {
            bar.button(
                rect,
                hit,
                &shown(view, item, focused),
                item.active || focused && view.ui.format_editing,
            );
        }
        if focused {
            let [x, y, w, h] = bar.px(rect);
            bar.ctx.surf.stroke_rounded_rect(
                [x + 1., y + 1., w - 2., h - 2.],
                4.,
                2.,
                view.palette.accent,
            );
        }
    });
}

pub(super) fn render_text(
    frame: &mut Frame<'_>,
    area: Rect,
    view: &StudioFrameView<'_>,
    hits: &mut HitMap<StudioHit>,
) {
    hits.push(area, StudioHit::ModalBackdrop);
    layout(view, area, |rect, hit, item, focused| {
        let heading = matches!(item.action, Command::Heading);
        if !heading {
            hits.push(rect, hit);
        }
        let mut style = if item.active {
            view.styles.brand_pill_style(false)
        } else if heading {
            view.styles.secondary_style()
        } else {
            view.styles.primary_style()
        };
        if focused {
            style = style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
        }
        let value = if let Some([r, g, b]) = item.swatch {
            Paragraph::new(if focused { "[]" } else { "██" }).style(style.fg(Color::Rgb(r, g, b)))
        } else {
            Paragraph::new(shown(view, item, focused)).style(style)
        };
        let draw_rect =
            if !heading && item.swatch.is_none() && rect.right() < area.right() && rect.width > 2 {
                Rect {
                    width: rect.width - 1,
                    ..rect
                }
            } else {
                rect
            };
        frame.render_widget(if heading { value } else { value.centered() }, draw_rect);
    });
}

#[cfg(test)]
fn press(app: &mut StudioApp, code: KeyCode) -> Option<InputOutcome> {
    handle_event(app, &Event::Key(KeyEvent::new(code, KeyModifiers::NONE)))
}

#[cfg(test)]
fn items(app: &StudioApp) -> Vec<Item> {
    fields(&app.frame_view()).into_iter().flatten().collect()
}

#[test]
fn arrange_buttons_fit_docked_drawer() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    app.perform_action(ActionId::InsertRect);
    app.toggle_drawer(super::DrawerKind::Format);
    let count = items(&app).len();
    for (w, h) in [(120, 40), (160, 48)] {
        let screen = Rect::new(0, 0, w, h);
        app.render_pixel_rgba(screen, (9, 18)).unwrap();
        // Focusing the last item scrolls the final rows into view.
        focus_item(&mut app, count - 1);
        app.render_pixel_rgba(screen, (9, 18)).unwrap();
        let panel = app.layout.right_drawer;
        assert_eq!(app.layout.canvas.right(), panel.x);
        for i in [count - 2, count - 1] {
            let hit = StudioHit::FormatField(i);
            let r = app.hits.find_rect(|h| *h == hit).unwrap();
            assert_eq!(r.intersection(panel), r);
            assert!(r.bottom() < panel.bottom());
            assert_eq!(app.hits.hit(r.right() - 1, r.bottom() - 1), Some(hit));
        }
    }
    Ok(())
}

#[test]
fn inspector_buttons_share_hits_in_both_views() -> Result<()> {
    use ratatui::{backend::TestBackend, crossterm::event::MouseEvent, Terminal};
    let mut app = StudioApp::blank(false, false)?;
    app.perform_action(ActionId::InsertRect);
    let shape_id = app.ui.selected_shape_id;
    app.toggle_drawer(super::DrawerKind::Format);
    let screen = Rect::new(0, 0, 160, 48);
    app.render_pixel_rgba(screen, (8, 16)).unwrap();
    let all = items(&app);
    assert_eq!(all.iter().filter(|i| i.swatch.is_some()).count(), 30);
    let mut terminal = Terminal::new(TestBackend::new(160, 48))?;
    let mut hits = HitMap::new();
    let mut scroll = None;
    for (i, item) in all.iter().enumerate() {
        if matches!(item.action, Command::Heading) {
            continue;
        }
        // Rows below the fold are checked once focus scrolls them in.
        focus_item(&mut app, i);
        let now = app.right_drawer.as_ref().map(|d| d.scroll);
        if scroll != Some(now) {
            scroll = Some(now);
            app.render_pixel_rgba(screen, (8, 16)).unwrap();
            hits = HitMap::new();
            let panel = area(app.layout);
            terminal.draw(|frame| render_text(frame, panel, &app.frame_view(), &mut hits))?;
        }
        let panel = area(app.layout);
        let hit = StudioHit::FormatField(i);
        let rect = hits.find_rect(|h| *h == hit).unwrap();
        assert!(rect.x > panel.x && rect.right() < panel.right());
        assert_eq!(app.hits.hit(rect.x, rect.y), Some(hit));
        if matches!(
            item.action,
            Command::Text(TextFormatPatch::Bold(_)) | Command::Shape(ShapeFormatPatch::Width(_))
        ) {
            let ev = Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: rect.x,
                row: rect.y,
                modifiers: KeyModifiers::NONE,
            });
            assert_eq!(handle_event(&mut app, &ev), Some(InputOutcome::Base));
            assert_eq!(app.ui.selected_shape_id, shape_id);
        }
    }
    let shape = app
        .session
        .deck()
        .shapes(app.ui.selected_slide_id)?
        .remove(0);
    let ShapeKind::Shape {
        line: Some(line),
        text: Some(text),
        ..
    } = shape.kind
    else {
        panic!()
    };
    assert_eq!(line.width_emu, Some(38100));
    assert_eq!(text.paragraphs[0].runs[0].style.bold, Some(true));
    Ok(())
}

#[test]
fn keyboard_walks_steps_and_edits_rows() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    app.perform_action(ActionId::InsertRect);
    app.toggle_drawer(super::DrawerKind::Format);
    let screen = Rect::new(0, 0, 120, 40);
    app.render_pixel_rgba(screen, (9, 18)).unwrap();
    assert!(app.drawer_focus);
    let all = items(&app);
    let focusable = (1..all.len())
        .filter(|&i| !matches!(all[i].action, Command::Heading))
        .collect::<Vec<_>>();
    for _ in &focusable {
        assert_eq!(press(&mut app, KeyCode::Down), Some(InputOutcome::Base));
    }
    assert_eq!(app.ui.format_focus, *focusable.last().unwrap());
    let rows = fields(&app.frame_view()).len();
    let visible = visible_rows(area(app.layout).inner(Margin::new(1, 0)));
    let scroll = app.right_drawer.as_ref().unwrap().scroll;
    assert_eq!(scroll, rows.saturating_sub(visible));
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.ui.format_focus, focusable[0]);
    assert_eq!(app.right_drawer.as_ref().unwrap().scroll, 0);
    press(&mut app, KeyCode::BackTab);
    assert_eq!(app.ui.format_focus, *focusable.last().unwrap());

    let find = |app: &StudioApp, f: &dyn Fn(&Command) -> bool| {
        items(app).iter().position(|i| f(&i.action)).unwrap()
    };
    let body = |app: &StudioApp| -> TextBody {
        let shape = app
            .session
            .deck()
            .shapes(app.ui.selected_slide_id)
            .unwrap()
            .remove(0);
        match shape.kind {
            ShapeKind::Shape { text, .. } => *text.unwrap_or_default(),
            _ => panic!(),
        }
    };
    // Space toggles, Left and Right step, Enter edits in place and Esc cancels first.
    let at = find(&app, &|c| {
        matches!(c, Command::Text(TextFormatPatch::Bold(_)))
    });
    focus_item(&mut app, at);
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(body(&app).paragraphs[0].runs[0].style.bold, Some(true));
    let at = find(&app, &|c| {
        matches!(c, Command::Text(TextFormatPatch::LineSpacingPct(_)))
    });
    focus_item(&mut app, at);
    press(&mut app, KeyCode::Right);
    assert_eq!(
        body(&app).paragraphs[0].style.line_spacing,
        Some(TextSpacing::Percent(115_000))
    );
    press(&mut app, KeyCode::Left);
    assert_eq!(
        body(&app).paragraphs[0].style.line_spacing,
        Some(TextSpacing::Percent(100_000))
    );
    let at = find(&app, &|c| matches!(c, Command::Edit(Field::FontSize, _)));
    focus_item(&mut app, at);
    press(&mut app, KeyCode::Enter);
    assert!(app.ui.format_editing);
    assert_eq!(app.ui.format_draft.parse::<f32>().ok(), Some(20.));
    press(&mut app, KeyCode::Esc);
    assert!(!app.ui.format_editing && app.right_drawer.is_some());
    press(&mut app, KeyCode::Enter);
    for code in [
        KeyCode::Backspace,
        KeyCode::Backspace,
        KeyCode::Char('3'),
        KeyCode::Char('2'),
    ] {
        press(&mut app, code);
    }
    // The draft is painted in both views while editing.
    app.render_pixel_rgba(screen, (9, 18)).unwrap();
    press(&mut app, KeyCode::Enter);
    assert!(!app.ui.format_editing);
    assert_eq!(
        body(&app).paragraphs[0].runs[0].style.size_100pt,
        Some(3200)
    );
    let at = find(&app, &|c| matches!(c, Command::Edit(Field::Fill, _)));
    focus_item(&mut app, at);
    press(&mut app, KeyCode::Enter);
    app.ui.format_draft = "#12AB34".into();
    press(&mut app, KeyCode::Enter);
    let shape = app
        .session
        .deck()
        .shapes(app.ui.selected_slide_id)?
        .remove(0);
    let ShapeKind::Shape { fill, .. } = shape.kind else {
        panic!()
    };
    assert_eq!(fill, super::solid([0x12, 0xAB, 0x34]));
    assert_eq!(app.ui.recent_colors.first(), Some(&[0x12, 0xAB, 0x34]));
    press(&mut app, KeyCode::Esc);
    assert!(app.right_drawer.is_none());
    Ok(())
}

#[test]
fn rows_follow_the_selection() -> Result<()> {
    let labels = |app: &StudioApp| items(app).into_iter().map(|i| i.label).collect::<Vec<_>>();
    let mut app = StudioApp::blank(false, false)?;
    app.toggle_drawer(super::DrawerKind::Format);
    let slide = labels(&app);
    assert!(slide[0].starts_with("Format Slide"));
    assert!([
        "Background…",
        "Slide size…",
        "Header & footer…",
        "Layout ›",
        "Theme ›"
    ]
    .iter()
    .all(|l| slide.iter().any(|s| s == l)));
    app.perform_action(ActionId::InsertRect);
    let shape = labels(&app);
    assert!(shape.iter().any(|l| l == "Clear formatting") && shape.iter().any(|l| l == "Shadow"));
    super::popovers::table_grid_insert(&mut app, 3, 3)?;
    let table = labels(&app);
    assert!(table[0].starts_with("Format Table"));
    assert!([
        "Header row",
        "Banded rows",
        "First column",
        "Last column",
        "Cell fill",
        "Borders"
    ]
    .iter()
    .all(|l| table.iter().any(|s| s == l)));
    app.perform_action(ActionId::InsertChart);
    app.finish_dialog(super::dialogs::DialogOutcome::Submit { secondary: false });
    let chart = labels(&app);
    assert!(chart[0].starts_with("Format Chart") && chart.iter().any(|l| l == "Edit data…"));
    app.perform_action(ActionId::InsertConnector);
    let line = labels(&app);
    assert!(line[0].starts_with("Format Line"));
    assert!(
        line.iter().any(|l| l.starts_with("Start")) && line.iter().any(|l| l.starts_with("End"))
    );
    Ok(())
}
