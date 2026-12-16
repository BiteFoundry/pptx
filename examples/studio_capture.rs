//! Render the same Studio and slideshow pixels used by the interactive terminal.
use anyhow::{Context, Result};
use bitefoundry_pptx::{
    ChartEditPayload, ChartGrouping, ChartKind, ChartSeriesData, ColorSpec, CommentAnchor,
    FillSpec, PptxEdit, ShapeGeom, ShapeKind, ShapeNode, TableCell, TableData, TableRow,
    TextAnchor, TextBody, TextBodyProps, TextParagraph, TextRun, TextStyle, Transform2D,
};
use pptx_cli::{
    ops::chart_workbook,
    session::DeckSession,
    studio::{input::handle_event, ActionId, RibbonTabId, StudioApp},
};
use ratatui::{
    crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind},
    layout::Rect,
};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

const AREA: Rect = Rect::new(0, 0, 160, 48);
const CELL: (u16, u16) = (9, 18);
const PT: i64 = 12700;
type Rgb = [u8; 3];
const INK: Rgb = [16, 38, 64];
const TEAL: Rgb = [0, 116, 110];
const MINT: Rgb = [94, 231, 191];
const WHITE: Rgb = [255; 3];

fn fill(rgb: Rgb) -> FillSpec {
    FillSpec::Solid(ColorSpec::Srgb(rgb, vec![]))
}

fn rect([x, y, w, h]: [i64; 4]) -> Transform2D {
    Transform2D {
        off_x: x * PT,
        off_y: y * PT,
        ext_cx: w * PT,
        ext_cy: h * PT,
        ..Default::default()
    }
}

fn text(value: &str, size: u32, color: Rgb, bold: bool) -> TextBody {
    TextBody {
        props: TextBodyProps {
            anchor: Some(TextAnchor::Center),
            ..Default::default()
        },
        paragraphs: vec![TextParagraph {
            runs: vec![TextRun {
                text: value.into(),
                style: TextStyle {
                    size_100pt: Some(size * 100),
                    fill: Some(fill(color)),
                    bold: Some(bold),
                    ..Default::default()
                },
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn shape(
    slide_id: u32,
    bounds: [i64; 4],
    preset: &str,
    fill: FillSpec,
    body: Option<TextBody>,
) -> PptxEdit {
    let name = body
        .as_ref()
        .map_or(preset, |t| &t.paragraphs[0].runs[0].text);
    PptxEdit::AddShape {
        slide_id,
        shape: Box::new(ShapeNode {
            id: 0,
            name: name.into(),
            alt_title: None,
            alt_desc: None,
            placeholder: None,
            raw_xfrm: Some(rect(bounds)),
            effective_xfrm: None,
            xml_span: Default::default(),
            style: None,
            locks: Default::default(),
            kind: ShapeKind::Shape {
                geom: Some(ShapeGeom::Preset {
                    name: preset.into(),
                    av_lst: vec![],
                }),
                fill,
                line: None,
                effects: Default::default(),
                text: body.map(Box::new),
            },
        }),
    }
}

fn label(slide: u32, bounds: [i64; 4], value: &str, size: u32, color: Rgb) -> PptxEdit {
    shape(
        slide,
        bounds,
        "rect",
        FillSpec::None,
        Some(text(value, size, color, true)),
    )
}

fn metrics() -> TableData {
    let rows = [
        ["Metric", "Q3", "Q4", "Change"],
        ["Revenue", "$3.0M", "$3.6M", "+20%"],
        ["Active accounts", "1,080", "1,260", "+180"],
        ["Renewal rate", "91%", "94%", "+3 pts"],
        ["Gross margin", "72%", "76%", "+4 pts"],
        ["Onboarding time", "8 days", "5 days", "3 days faster"],
    ]
    .into_iter()
    .enumerate()
    .map(|(row, values)| {
        let cells = values
            .into_iter()
            .enumerate()
            .map(|(col, value)| {
                let (bg, fg) = match (row, col) {
                    (0, _) => (INK, WHITE),
                    (_, 3) => ([218, 246, 237], TEAL),
                    _ if row % 2 == 0 => ([235, 241, 248], INK),
                    _ => ([248, 250, 253], INK),
                };
                TableCell {
                    grid_span: 1,
                    row_span: 1,
                    h_merge: false,
                    v_merge: false,
                    text: text(value, 19, fg, row == 0 || col == 0 || col == 3),
                    fill: fill(bg),
                    borders: Default::default(),
                    ..Default::default()
                }
            })
            .collect();
        TableRow {
            height_emu: 55 * PT,
            cells,
        }
    })
    .collect();
    TableData {
        rows,
        cols_emu: [310, 165, 165, 220].map(|v| v * PT).into(),
        first_row: true,
        ..Default::default()
    }
}

fn demo() -> Result<StudioApp> {
    let mut session = DeckSession::blank()?;
    let layout = session
        .deck()
        .layouts()
        .iter()
        .find(|l| l.kind.as_deref() == Some("blank"))
        .context("Missing blank layout")?
        .part_path
        .clone();
    let slides = (1..4)
        .map(|index| PptxEdit::AddSlide {
            index,
            layout_part: layout.clone(),
        })
        .collect::<Vec<_>>();
    session.apply_edits(&slides, &Default::default())?;
    let [cover, growth, table, backup] =
        std::array::from_fn(|i| session.deck().slides()[i].slide_id);
    let series = [
        ("Prior year", [1.6, 1.9, 2.1, 2.4], [144, 172, 213]),
        ("Current year", [2.1, 2.5, 3.0, 3.6], TEAL),
    ]
    .map(|(name, values, color)| ChartSeriesData {
        name: name.into(),
        categories: ["Q1", "Q2", "Q3", "Q4"].map(String::from).into(),
        values: values.map(Some).into(),
        x_values: vec![],
        color: Some(ColorSpec::Srgb(color, vec![])),
        ..Default::default()
    })
    .to_vec();
    let book = chart_workbook(session.deck(), None, ChartKind::Col, &series)?;
    let mut edits = vec![
        PptxEdit::SetSlideLayout { slide_id:cover,layout_part:layout.clone() },
        PptxEdit::SetSlideBackground { slide_id:cover, fill:fill(INK) },
        label(cover,[50,72,600,46],"TIDELINE    /    FINANCE",18,MINT),
        label(cover,[46,190,590,100],"Q4 in review",70,WHITE),
        label(cover,[50,298,570,54],"Revenue, renewals and operating margins",23,[190,216,241]),
        shape(cover,[655,144,254,254],"ellipse",fill(TEAL),None),
        shape(cover,[701,264,40,65],"rect",fill(WHITE),None),
        shape(cover,[762,219,40,110],"rect",fill(WHITE),None),
        shape(cover,[823,185,40,144],"rect",fill(MINT),None),
        label(growth,[42,18,840,38],"TIDELINE    /    Q4 PERFORMANCE",15,TEAL),
        label(growth,[40,56,880,62],"Quarterly revenue rose 20% to $3.6M",37,INK),
        label(growth,[43,135,570,38],"Revenue by quarter ($ millions)",19,INK),
        PptxEdit::UpsertChart {slide_id:growth, shape_id:None,xfrm:Some(rect([40,181,552,316])),
            payload:Box::new(ChartEditPayload {kind:Some(ChartKind::Col),grouping:Some(ChartGrouping::Clustered),
                series:Some(series),workbook_bytes:Some(book),..Default::default()})},
        PptxEdit::SetNotes {slide_id:growth,body:text("Q4 sales grew by $600,000 over Q3. We added 180 active accounts and renewed 94% of contracts up for renewal.",16,INK,false)},
        label(table,[42,18,800,38],"TIDELINE    /    OPERATIONS",15,TEAL),
        label(table,[40,56,880,62],"Q4 metrics",39,INK),
        PptxEdit::SetTable {slide_id:table,shape_id:None,xfrm:Some(rect([50,142,860,330])),table:metrics()},
        PptxEdit::SetNotes {slide_id:table,body:text("Walk through the three days saved on onboarding. Ask the team which steps still require manual review.",16,INK,false)},
        PptxEdit::SetSlideHidden {slide_id:backup, hidden:true},
        PptxEdit::SetSlideBackground {slide_id:backup,fill:fill(TEAL)},
        label(backup,[48,178,780,80],"Metric definitions",48,WHITE),
        label(backup,[50,277,856,52],"Active accounts include customers with a paid subscription at quarter end.",20,WHITE),
    ];
    for (i, (value, caption)) in [
        ("1,260", "Active accounts"),
        ("94%", "Renewal rate"),
        ("76%", "Gross margin"),
    ]
    .into_iter()
    .enumerate()
    {
        let y = 138 + i as i64 * 124;
        let (bg, fg, accent) = if i == 0 {
            (INK, WHITE, MINT)
        } else {
            ([236, 244, 247], INK, TEAL)
        };
        edits.extend([
            shape(growth, [639, y, 271, 108], "rect", fill(bg), None),
            label(growth, [652, y + 7, 240, 54], value, 35, fg),
            label(growth, [652, y + 61, 240, 36], caption, 17, accent),
        ]);
    }
    for (author, text) in [
        ("Mina Lee", "Which onboarding steps saved the most time?"),
        (
            "Sam Park",
            "We now verify accounts and collect billing details in parallel.",
        ),
    ] {
        edits.push(PptxEdit::AddComment {
            slide_id: table,
            author: author.into(),
            text: text.into(),
            anchor: CommentAnchor::Slide,
        });
    }
    session.apply_edits(&edits, &Default::default())?;
    let card = session
        .deck()
        .shapes(growth)?
        .into_iter()
        .find(|s| s.raw_xfrm == Some(rect([639, 138, 271, 108])))
        .context("Missing active accounts card")?;
    let mut app = StudioApp::new(session, false, false);
    app.select_slide(growth);
    app.ui.active_tab = RibbonTabId::Home;
    app.ui.selected_shape_id = Some(card.id);
    Ok(app)
}

fn capture(app: &mut StudioApp, path: &Path) -> Result<()> {
    let (w, h, rgba) = app
        .render_pixel_rgba(AREA, CELL)
        .context("Unable to composite Studio frame")?;
    image::save_buffer(path, &rgba, w, h, image::ColorType::Rgba8)?;
    println!("Wrote {} ({w}x{h})", path.display());
    Ok(())
}

fn main() -> Result<()> {
    let mode = env::var("DEMO_THEME_MODE").unwrap_or_else(|_| "dark".into());
    let dir = env::var_os("DEMO_PIXEL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| env::temp_dir().join("studio-capture").join(&mode));
    fs::create_dir_all(&dir)?;
    let dark = !mode.eq_ignore_ascii_case("light");
    let theme_id = if dark {
        "editorial-dark"
    } else {
        "editorial-light"
    };
    let mut blank = StudioApp::blank(false, false)?;
    blank.ui.dark = dark;
    blank.ui.theme_id = theme_id.into();
    capture(&mut blank, &dir.join("blank_title.png"))?;
    let mut app = demo()?;
    app.ui.dark = dark;
    app.ui.theme_id = theme_id.into();
    app.perform_action(ActionId::ToggleFormatDrawer);
    capture(&mut app, &dir.join("studio_format.png"))?;
    app.perform_action(ActionId::ToggleFormatDrawer);
    app.select_slide_by_index(2);
    let id = app.session.deck().tables(app.ui.selected_slide_id)?[0].0;
    app.ui.selected_shape_id = Some(id);
    app.ui.table_cell = Some((id, 3, 2));
    handle_event(
        &mut app,
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        AREA,
    );
    anyhow::ensure!(app.draft == "94%", "Missing active renewal cell");
    capture(&mut app, &dir.join("studio_table.png"))?;
    app.cancel_inline_edit();
    app.select_slide_by_index(2);
    app.ui.active_tab = RibbonTabId::Review;
    app.perform_action(ActionId::ToggleReviewDrawer);
    capture(&mut app, &dir.join("studio_review.png"))?;
    app.perform_action(ActionId::ToggleReviewDrawer);
    for code in [KeyCode::F(5), KeyCode::Char('l')] {
        handle_event(
            &mut app,
            Event::Key(KeyEvent::new(code, KeyModifiers::NONE)),
            AREA,
        );
    }
    app.render_pixel_rgba(AREA, CELL)
        .context("Unable to lay out slideshow")?;
    for i in 0..18 {
        let mouse = MouseEvent {
            kind: MouseEventKind::Moved,
            column: 112 + i,
            row: 37 - i * i / 32,
            modifiers: KeyModifiers::NONE,
        };
        handle_event(&mut app, Event::Mouse(mouse), AREA);
    }
    capture(&mut app, &dir.join("slideshow.png"))?;
    // Split Presenter View (P) on slide 2 with speaker notes visible
    for code in [KeyCode::Right, KeyCode::Char('p')] {
        handle_event(
            &mut app,
            Event::Key(KeyEvent::new(code, KeyModifiers::NONE)),
            AREA,
        );
    }
    capture(&mut app, &dir.join("studio_presenter.png"))?;
    app.exit_slideshow();
    // Slide Sorter
    app.perform_action(ActionId::ViewSlideSorter);
    capture(&mut app, &dir.join("studio_sorter.png"))?;
    // Slide Master (TitleAndContent layout so placeholders are visible)
    app.perform_action(ActionId::ViewSlideMaster);
    if let Some(layout) = app
        .session
        .deck()
        .layouts()
        .iter()
        .find(|l| l.kind.as_deref() == Some("obj"))
    {
        app.ui.master_part = Some(layout.part_path.clone());
    }
    capture(&mut app, &dir.join("studio_master.png"))?;
    // Selection Pane + Rulers + Gridlines + Find bar in Normal view
    app.perform_action(ActionId::ViewNormal);
    app.select_slide_by_index(1);
    app.ui.show_rulers = true;
    app.ui.show_gridlines = true;
    app.perform_action(ActionId::ToggleSelectionPane);
    capture(&mut app, &dir.join("studio_selection.png"))?;
    app.ui.show_rulers = false;
    app.ui.show_gridlines = false;
    // Transitions drawer
    app.ui.active_tab = RibbonTabId::Transitions;
    app.perform_action(ActionId::ToggleTransitionsDrawer);
    capture(&mut app, &dir.join("studio_transitions.png"))?;
    app.perform_action(ActionId::ToggleTransitionsDrawer);
    // Live App Theme Picker
    app.perform_action(ActionId::OpenThemePicker);
    capture(&mut app, &dir.join("studio_theme_picker.png"))?;
    handle_event(
        &mut app,
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        AREA,
    );
    Ok(())
}
