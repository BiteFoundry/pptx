//! Pixel and terminal inspectors share field order, values and hit rectangles.
use super::{
    canvas_edit::{self, apply, selection, transform},
    chrome::Chrome,
    input::InputOutcome,
    popovers::{self, TransformDraft},
    ActionId, EditMode, StudioApp, StudioFrameView, StudioHit,
};
use anyhow::{ensure, Result};
use bitefoundry_pixel_ui::{DrawCtx, UiFontRole};
use bitefoundry_pptx::{
    BulletSpec, FillSpec, GraphicFrameKind, PptxEdit, ShapeKind, TextAlign, TextBody, TextStyle,
};
use bitefoundry_tui_mouse::HitMap;
use ratatui::{
    crossterm::event::{Event, KeyCode, MouseButton, MouseEventKind},
    layout::{Margin, Rect},
    style::Color,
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

#[derive(Clone)]
pub(super) enum TextFormatPatch {
    Font(String),
    Size(u32),
    Bold(bool),
    Italic(bool),
    Underline(bool),
    Align(TextAlign),
    Bullets(bool),
    Color(Option<[u8; 3]>),
}
#[derive(Clone)]
pub(super) enum ShapeFormatPatch {
    Fill(FillSpec),
    Outline(FillSpec),
    Width(i64),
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
    for (i, p) in body.paragraphs.iter_mut().enumerate().take(b + 1).skip(a) {
        match patch {
            Align(v) => {
                p.style.align = Some(v.clone());
                continue;
            }
            Bullets(on) => {
                p.style.bullet = Some(if *on {
                    BulletSpec::Char("•".into())
                } else {
                    BulletSpec::None
                });
                continue;
            }
            _ => {}
        }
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
                Underline(on) => s.underline = Some(if *on { "s" } else { "none" }.into()),
                Color(rgb) => s.fill = rgb.map(super::solid),
                Align(_) | Bullets(_) => unreachable!(),
            }
        }
        p.runs.extend(middle);
        p.runs.extend(tail);
    }
}

pub(super) fn apply_text_format(app: &mut StudioApp, patch: TextFormatPatch) -> Result<()> {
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
        let shape_id = shape.id;
        match shape.kind {
            ShapeKind::Shape { text, .. } => {
                let mut text = *text.unwrap_or_default();
                patch_body(&mut text, &patch, None);
                edits.push(PptxEdit::SetText {
                    slide_id,
                    shape_id,
                    text,
                });
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::Table(mut table)) => {
                for (i, row) in table.rows.iter_mut().enumerate() {
                    for (j, cell) in row.cells.iter_mut().enumerate() {
                        if !cell.h_merge
                            && !cell.v_merge
                            && app.ui.table_cell.is_none_or(|key| key == (shape_id, i, j))
                        {
                            patch_body(&mut cell.text, &patch, None);
                        }
                    }
                }
                edits.push(PptxEdit::SetTable {
                    slide_id,
                    shape_id: Some(shape_id),
                    xfrm: None,
                    table,
                });
            }
            _ => {}
        }
    }
    ensure!(!edits.is_empty(), "Select a shape with text");
    apply(app, &edits, ids)
}

pub(super) fn apply_shape_format(app: &mut StudioApp, patch: ShapeFormatPatch) -> Result<()> {
    if app.manip.text_draft.is_some() {
        canvas_edit::finish_text(app, true)?;
    }
    let slide_id = app.ui.selected_slide_id;
    let ids = selection(app);
    let mut edits = vec![];
    for mut shape in app
        .session
        .deck()
        .shapes(slide_id)?
        .into_iter()
        .filter(|s| ids.contains(&s.id))
    {
        if let ShapeKind::Shape { fill, line, .. } = &mut shape.kind {
            match &patch {
                ShapeFormatPatch::Fill(f) => fill.clone_from(f),
                ShapeFormatPatch::Outline(f) => line.get_or_insert_default().fill = f.clone(),
                ShapeFormatPatch::Width(w) => {
                    let l = line.get_or_insert_default();
                    l.width_emu = Some(*w);
                    if matches!(l.fill, FillSpec::None | FillSpec::Inherit) {
                        l.fill = super::accent();
                    }
                }
            }
            edits.push(PptxEdit::UpdateShape {
                slide_id,
                shape: Box::new(shape),
            });
        }
    }
    ensure!(!edits.is_empty(), "Select a shape");
    apply(app, &edits, ids)
}

enum Command {
    Heading,
    Close,
    Text(TextFormatPatch),
    Shape(ShapeFormatPatch),
    Geometry,
    Arrange(ActionId),
}

struct Item {
    label: String,
    action: Command,
    active: bool,
    swatch: Option<[u8; 3]>,
}
fn button(label: impl Into<String>, action: Command, active: bool) -> Item {
    Item {
        label: label.into(),
        action,
        active,
        swatch: None,
    }
}
fn palette(current: Option<&FillSpec>, command: impl Fn([u8; 3]) -> Command) -> Vec<Item> {
    COLORS
        .into_iter()
        .map(|rgb| Item {
            label: String::new(),
            action: command(rgb),
            active: current == Some(&super::solid(rgb)),
            swatch: Some(rgb),
        })
        .collect()
}

fn fields(view: &StudioFrameView<'_>) -> Vec<Vec<Item>> {
    use Command::*;
    use ShapeFormatPatch::*;
    use TextFormatPatch::*;
    let ko = view.ui.ko;
    let label = |en, kr| if ko { kr } else { en };
    let mut rows = vec![vec![button(
        label("Format Shape   ×", "도형 서식   ×"),
        Close,
        true,
    )]];
    let shape = view.ui.selected_shape_id.and_then(|id| {
        super::selected_shape(view.deck.shapes(view.ui.selected_slide_id).ok()?, id)
    });
    if shape.is_none() && view.manip.text_draft.is_none() {
        rows.push(vec![button(
            label("Select a shape", "도형을 선택하세요"),
            Heading,
            false,
        )]);
        return rows;
    }
    let (body, fill, line) = match shape.as_ref().map(|s| &s.kind) {
        Some(ShapeKind::Shape {
            text, fill, line, ..
        }) => (text.as_deref(), Some(fill), line.as_ref()),
        Some(ShapeKind::GraphicFrame(GraphicFrameKind::Table(t))) => {
            let (_, r, c) = view
                .ui
                .table_cell
                .filter(|v| Some(v.0) == view.ui.selected_shape_id)
                .unwrap_or_default();
            (
                t.rows.get(r).and_then(|r| r.cells.get(c)).map(|c| &c.text),
                None,
                None,
            )
        }
        _ => (None, None, None),
    };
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
    let font = style.latin.as_deref().unwrap_or(FONTS[0]);
    let next = FONTS
        .iter()
        .position(|f| *f == font)
        .map_or(0, |i| (i + 1) % FONTS.len());
    let size = style.size_100pt.or(p.size_100pt).unwrap_or(1800);
    let bold = style.bold.or(p.bold).unwrap_or(false);
    let italic = style.italic.or(p.italic).unwrap_or(false);
    let underline = style.underline.as_deref().is_some_and(|v| v != "none");
    let bullets = matches!(
        p.bullet,
        Some(BulletSpec::Char(_) | BulletSpec::AutoNum { .. })
    );
    let heading = |text: &str| vec![button(text, Heading, false)];
    rows.push(heading(label("Text", "텍스트")));
    rows.push(vec![button(
        format!("{font}  ›"),
        Text(Font(FONTS[next].into())),
        false,
    )]);
    rows.push(vec![
        button("−", Text(Size(size.saturating_sub(100).max(100))), false),
        button(format!("{} pt", size as f32 / 100.), Heading, false),
        button("+", Text(Size(size.saturating_add(100))), false),
    ]);
    rows.push(vec![
        button("B", Text(Bold(!bold)), bold),
        button("I", Text(Italic(!italic)), italic),
        button("U", Text(Underline(!underline)), underline),
        button("• ≡", Text(Bullets(!bullets)), bullets),
    ]);
    rows.push(
        [
            ("L", TextAlign::Left),
            ("C", TextAlign::Center),
            ("R", TextAlign::Right),
        ]
        .into_iter()
        .map(|(name, align)| {
            let active = p.align.as_ref().unwrap_or(&TextAlign::Left) == &align;
            button(name, Text(Align(align)), active)
        })
        .collect(),
    );
    rows.push(heading(label("Text color", "글자색")));
    rows.push(palette(style.fill.as_ref(), |rgb| Text(Color(Some(rgb)))));
    for (title, current, patch) in [
        (
            label("Shape · Fill", "도형 · 채우기"),
            fill,
            Fill as fn(FillSpec) -> ShapeFormatPatch,
        ),
        (label("Outline", "윤곽선"), line.map(|l| &l.fill), Outline),
    ] {
        rows.push(vec![
            button(title, Heading, false),
            button(
                label("None", "없음"),
                Shape(patch(FillSpec::None)),
                current == Some(&FillSpec::None),
            ),
        ]);
        rows.push(palette(current, |rgb| Shape(patch(super::solid(rgb)))));
    }
    rows.push(
        (1..=3)
            .map(|w| {
                button(
                    format!("{w} pt"),
                    Shape(Width(w * 12700)),
                    line.and_then(|l| l.width_emu) == Some(w * 12700),
                )
            })
            .collect(),
    );
    if let Some(x) = shape.as_ref().and_then(transform) {
        rows.push(heading(label(
            "Position & Arrange · pt",
            "위치 및 정렬 · pt",
        )));
        let [x, y, w, h, rot] = TransformDraft::from(&x).fields();
        rows.push(vec![button(
            format!("X {x}    Y {y}    {rot}°"),
            Geometry,
            false,
        )]);
        rows.push(vec![button(
            format!("W {w}    H {h}   F4"),
            Geometry,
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
                        button(if ko { a.label(true) } else { name }, Arrange(a), false)
                    })
                    .collect(),
            );
        }
    }
    rows
}

fn invoke(app: &mut StudioApp, action: Command) -> Result<()> {
    match action {
        Command::Text(p) => return apply_text_format(app, p),
        Command::Shape(p) => return apply_shape_format(app, p),
        Command::Heading => return Ok(()),
        _ => {}
    }
    if app.manip.text_draft.is_some() {
        canvas_edit::finish_text(app, true)?;
    }
    match action {
        Command::Geometry => popovers::open(app)?,
        Command::Arrange(a) => canvas_edit::perform_action(app, a)?,
        Command::Close => app.right_drawer = None,
        _ => {}
    }
    Ok(())
}

fn area(layout: super::StudioLayout) -> Rect {
    layout.right_drawer_overlay.unwrap_or(layout.right_drawer)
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
    match ev {
        Event::Key(k) if k.code == KeyCode::Esc && matches!(app.ui.edit_mode, EditMode::Normal) => {
            app.right_drawer = None
        }
        Event::Mouse(m) if area(app.layout).contains((m.column, m.row).into()) => match m.kind {
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let view = app.frame_view();
                let max = fields(&view)
                    .len()
                    .saturating_sub(area(view.layout).height as usize);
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
                if let Err(e) = invoke(app, action) {
                    app.toasts.error(e.to_string());
                }
            }
            _ => return None,
        },
        _ => return None,
    }
    Some(InputOutcome::Base)
}

fn layout(view: &StudioFrameView<'_>, area: Rect, mut draw: impl FnMut(Rect, StudioHit, &Item)) {
    let area = area.inner(Margin::new(1, 0));
    let rows = fields(view);
    let scroll = view
        .right_drawer
        .map_or(0, |d| d.scroll)
        .min(rows.len().saturating_sub(area.height as usize));
    let mut index = 0;
    let mut y = area.y;
    // Leave a bottom inset for the final row of arrange buttons.
    let mut extra = area.height.saturating_sub(rows.len() as u16 + 1);
    for (i, row) in rows.iter().enumerate() {
        let taller = extra > 0
            && row
                .iter()
                .any(|item| item.swatch.is_none() && !matches!(item.action, Command::Heading));
        let height = 1 + u16::from(taller);
        extra -= u16::from(taller);
        let count = row.len() as u16;
        for (col, item) in row.iter().enumerate() {
            if (scroll..scroll + area.height as usize).contains(&i) {
                let x = |n: u16| area.x + ((area.width as u32 * n as u32) / count as u32) as u16;
                let l = x(col as u16);
                let w = x(col as u16 + 1) - l;
                if w > 0 {
                    draw(
                        Rect::new(l, y, w, height),
                        StudioHit::FormatField(index),
                        item,
                    );
                }
            }
            index += 1;
        }
        if i >= scroll {
            y = y.saturating_add(height);
        }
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
    layout(view, area, |rect, hit, item| {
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
            bar.button(rect, hit, &item.label, item.active);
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
    layout(view, area, |rect, hit, item| {
        let heading = matches!(item.action, Command::Heading);
        if !heading {
            hits.push(rect, hit);
        }
        let style = if item.active {
            view.styles.brand_pill_style(false)
        } else if heading {
            view.styles.secondary_style()
        } else {
            view.styles.primary_style()
        };
        let value = if let Some([r, g, b]) = item.swatch {
            Paragraph::new("██").style(style.fg(Color::Rgb(r, g, b)))
        } else {
            Paragraph::new(item.label.as_str()).style(style)
        };
        frame.render_widget(if heading { value } else { value.centered() }, rect);
    });
}

#[test]
fn arrange_buttons_fit_docked_drawer() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    app.perform_action(ActionId::InsertRect);
    app.toggle_drawer(super::DrawerKind::Format);
    let count = fields(&app.frame_view()).into_iter().flatten().count();
    for (w, h) in [(120, 40), (160, 48)] {
        app.render_pixel_rgba(Rect::new(0, 0, w, h), (9, 18))
            .unwrap();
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
    use ratatui::{
        backend::TestBackend,
        crossterm::event::{KeyModifiers, MouseEvent},
        Terminal,
    };
    let mut app = StudioApp::blank(false, false)?;
    app.perform_action(ActionId::InsertRect);
    let shape_id = app.ui.selected_shape_id;
    app.toggle_drawer(super::DrawerKind::Format);
    app.render_pixel_rgba(Rect::new(0, 0, 160, 48), (8, 16))
        .unwrap();
    let panel = area(app.layout);
    let mut terminal = Terminal::new(TestBackend::new(160, 48))?;
    let mut hits = HitMap::new();
    terminal.draw(|frame| render_text(frame, panel, &app.frame_view(), &mut hits))?;
    let items = fields(&app.frame_view())
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    assert_eq!(items.iter().filter(|i| i.swatch.is_some()).count(), 30);
    for (i, item) in items.iter().enumerate() {
        if matches!(item.action, Command::Heading) {
            continue;
        }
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
