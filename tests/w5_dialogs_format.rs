//! Stage 3A-1 dialogs and format drawer: structured dialogs write real edits,
//! the drawer patches text, shapes and tables and walks by keyboard, and the
//! export dialog honours slide ranges, hidden slides, paper and HTML/SVG.
use anyhow::Result;
use bitefoundry_pptx::{
    ChartKind, HyperlinkAction, PptxEdit, ShapeGeom, ShapeKind, TextAlign, TextBody, TextParagraph,
    TextRun, TextSpacing, WorkingParts,
};
use pptx_cli::{
    export::{PaperSize, PdfLayout},
    studio::{
        dialogs::{DialogState, FieldKind},
        export_dialog,
        format_drawer::{
            apply_shape_format, apply_table_format, apply_text_format, ShapeFormatPatch,
            TableFormatPatch, TextFormatPatch,
        },
        input::handle_event,
        popovers, ActionId, EditMode, StudioApp,
    },
};
use ratatui::{
    crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers},
    layout::Rect,
};
use std::fs;
use tempfile::tempdir;

const AREA: Rect = Rect::new(0, 0, 160, 48);

fn dialog(app: &mut StudioApp, action: ActionId) -> Result<DialogState> {
    popovers::open_dialog(app, action)?;
    match std::mem::replace(&mut app.ui.edit_mode, EditMode::Normal) {
        EditMode::Dialog(d) => Ok(*d),
        _ => anyhow::bail!("{action:?} opened no dialog"),
    }
}

fn set(d: &mut DialogState, id: &str, to: &str) {
    match &mut d
        .field_mut(id)
        .unwrap_or_else(|| panic!("no field {id}"))
        .kind
    {
        FieldKind::Text { value, .. }
        | FieldKind::Number { value, .. }
        | FieldKind::ColorHex { value, .. } => *value = to.into(),
        FieldKind::Select { selected, .. } | FieldKind::ChoiceButtons { selected, .. } => {
            *selected = to.parse().unwrap()
        }
        FieldKind::Checkbox { checked } => *checked = to == "on",
        FieldKind::FileList { path_input, .. } => *path_input = to.into(),
        _ => panic!("cannot set {id}"),
    }
}

fn slide_id(app: &StudioApp) -> u32 {
    app.current_slide_id().unwrap()
}

fn selected(app: &StudioApp) -> u32 {
    *app.manip.selected_ids.iter().next().expect("a selection")
}

fn shape(app: &StudioApp, id: u32) -> ShapeKind {
    let shapes = app.session.deck().shapes(slide_id(app)).unwrap();
    shapes.into_iter().find(|s| s.id == id).unwrap().kind
}

fn body_of(app: &StudioApp, id: u32) -> TextBody {
    match shape(app, id) {
        ShapeKind::Shape { text, .. } => *text.unwrap_or_default(),
        _ => panic!("not a text shape"),
    }
}

fn plain(text: &str) -> TextBody {
    let run = TextRun {
        text: text.into(),
        ..Default::default()
    };
    TextBody {
        paragraphs: vec![TextParagraph {
            runs: vec![run],
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// A selected rectangle holding `text`.
fn rect_with(app: &mut StudioApp, text: &str) -> Result<u32> {
    app.perform_action(ActionId::InsertRect);
    let (slide_id, shape_id) = (slide_id(app), selected(app));
    let edit = PptxEdit::SetText {
        slide_id,
        shape_id,
        text: plain(text),
    };
    app.session.apply_edits(&[edit], &Default::default())?;
    Ok(shape_id)
}

fn slide_xml(app: &StudioApp, index: usize) -> String {
    let deck = app.session.deck();
    let part = &deck.slides()[index].part_path;
    String::from_utf8(WorkingParts::new(deck.package()).read(part).unwrap()).unwrap()
}

#[test]
fn underline_writes_the_single_line_value() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let id = rect_with(&mut app, "Hello")?;
    apply_text_format(&mut app, TextFormatPatch::Underline(true))?;
    assert_eq!(
        body_of(&app, id).paragraphs[0].runs[0]
            .style
            .underline
            .as_deref(),
        Some("sng")
    );
    assert!(slide_xml(&app, 0).contains("u=\"sng\""));
    apply_text_format(&mut app, TextFormatPatch::Underline(false))?;
    assert_eq!(
        body_of(&app, id).paragraphs[0].runs[0]
            .style
            .underline
            .as_deref(),
        Some("none")
    );
    Ok(())
}

#[test]
fn table_dialog_and_grid_insert_tables_with_styles() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let mut d = dialog(&mut app, ActionId::InsertTable)?;
    set(&mut d, "rows", "2");
    set(&mut d, "cols", "5");
    set(&mut d, "style", "1");
    popovers::apply_dialog(&mut app, d, false)?;
    popovers::table_grid_insert(&mut app, 3, 4)?;
    let tables = app.session.deck().tables(slide_id(&app))?;
    let [(_, styled), (_, grid)] = &tables[..] else {
        panic!("expected two tables")
    };
    assert_eq!((styled.rows.len(), styled.cols_emu.len()), (2, 5));
    assert_eq!(
        styled.style_id.as_deref(),
        Some(popovers::table_style_presets()[0].0)
    );
    assert!(styled.first_row && styled.band_row);
    assert_eq!((grid.rows.len(), grid.cols_emu.len()), (3, 4));
    assert!(grid.first_row);
    Ok(())
}

#[test]
fn chart_dialog_creates_and_edits_charts() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let mut d = dialog(&mut app, ActionId::InsertChart)?;
    set(&mut d, "title", "Revenue");
    popovers::apply_dialog(&mut app, d, false)?;
    let chart = app.session.deck().charts(slide_id(&app))?.remove(0);
    assert_eq!(
        (chart.kind, chart.title.as_deref()),
        (ChartKind::Col, Some("Revenue"))
    );
    assert_eq!(chart.series.len(), 2);
    assert!(chart.workbook_part.is_some());

    let mut d = dialog(&mut app, ActionId::EditChartData)?;
    set(&mut d, "kind", "2");
    set(&mut d, "title", "Trend");
    let Some(FieldKind::Grid { rows, .. }) = d.field_mut("data").map(|f| &mut f.kind) else {
        panic!("no data grid")
    };
    rows[0][1] = "9".into();
    popovers::apply_dialog(&mut app, d, false)?;
    popovers::set_chart_options(&mut app, Some("b"), Some(true))?;
    let chart = app.session.deck().charts(slide_id(&app))?.remove(0);
    assert_eq!(
        (chart.kind, chart.title.as_deref()),
        (ChartKind::Line, Some("Trend"))
    );
    assert_eq!(chart.series[0].values[0], Some(9.));
    assert_eq!(chart.legend.and_then(|l| l.position).as_deref(), Some("b"));
    assert!(chart.data_labels.is_some_and(|l| l.show_value));
    Ok(())
}

#[test]
fn picture_dialog_inserts_png_and_svg_and_updates_effects() -> Result<()> {
    let dir = tempdir()?;
    let png = dir.path().join("wide.png");
    image::RgbaImage::new(40, 20).save(&png)?;
    let svg = dir.path().join("mark.svg");
    fs::write(
        &svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="30" height="10"><rect width="30" height="10" fill="red"/></svg>"#,
    )?;
    let mut app = StudioApp::blank(false, false)?;
    let mut d = dialog(&mut app, ActionId::InsertPicture)?;
    set(&mut d, "file", &png.to_string_lossy());
    set(&mut d, "alt_title", "Logo");
    popovers::apply_dialog(&mut app, d, false)?;
    let deck = app.session.deck();
    let pic = deck.shapes(slide_id(&app))?.pop().unwrap();
    let xfrm = pic.raw_xfrm.unwrap();
    let ratio = xfrm.ext_cx as f64 / xfrm.ext_cy as f64;
    assert!((ratio - 2.).abs() < 0.01, "{ratio}");
    assert_eq!(pic.alt_title.as_deref(), Some("Logo"));

    let mut d = dialog(&mut app, ActionId::InsertPicture)?;
    set(&mut d, "file", &svg.to_string_lossy());
    popovers::apply_dialog(&mut app, d, false)?;
    let ShapeKind::Picture {
        svg_part_path,
        part_path,
        ..
    } = shape(&app, selected(&app))
    else {
        panic!("not a picture")
    };
    assert!(svg_part_path.is_some_and(|p| p.ends_with(".svg")));
    assert!(part_path.ends_with(".png"));

    let mut d = dialog(&mut app, ActionId::CropPicture)?;
    set(&mut d, "crop_l", "60");
    set(&mut d, "crop_r", "40");
    assert!(popovers::apply_dialog(&mut app, d.clone(), false).is_err());
    set(&mut d, "crop_l", "10");
    set(&mut d, "crop_r", "0");
    set(&mut d, "grayscale", "on");
    set(&mut d, "opacity", "50");
    set(&mut d, "alt_desc", "A red bar");
    popovers::apply_dialog(&mut app, d, false)?;
    let id = selected(&app);
    let ShapeKind::Picture { crop, effects, .. } = shape(&app, id) else {
        panic!("not a picture")
    };
    assert_eq!(crop.map(|c| c.left), Some(10_000));
    assert!(effects.grayscale);
    assert_eq!(effects.alpha_mod_fix, Some(50_000));
    let deck = app.session.deck();
    let node = deck
        .shapes(slide_id(&app))?
        .into_iter()
        .find(|s| s.id == id)
        .unwrap();
    assert_eq!(node.alt_desc.as_deref(), Some("A red bar"));
    Ok(())
}

#[test]
fn hyperlink_dialog_links_jumps_refuses_scripts_and_removes() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    app.perform_action(ActionId::NewSlide);
    app.select_slide_by_index(0);
    let id = rect_with(&mut app, "Docs")?;
    let link = |app: &StudioApp| body_of(app, id).paragraphs[0].runs[0].hyperlink.clone();
    let mut d = dialog(&mut app, ActionId::InsertHyperlink)?;
    set(&mut d, "url", "example.com/docs");
    popovers::apply_dialog(&mut app, d, false)?;
    assert_eq!(
        link(&app),
        Some(HyperlinkAction::External("https://example.com/docs".into()))
    );

    let mut d = dialog(&mut app, ActionId::InsertHyperlink)?;
    set(&mut d, "mode", "1");
    set(&mut d, "slide", "1");
    popovers::apply_dialog(&mut app, d, false)?;
    let second = app.session.deck().slides()[1].slide_id;
    assert!(
        matches!(link(&app), Some(HyperlinkAction::SlideJump { target_slide_id, .. }) if target_slide_id == second)
    );

    let mut d = dialog(&mut app, ActionId::InsertHyperlink)?;
    set(&mut d, "mode", "0");
    set(&mut d, "url", "JavaScript:alert(1)");
    assert!(popovers::apply_dialog(&mut app, d.clone(), false).is_err());
    assert!(popovers::checked_url("data:text/html,x").is_err());
    assert_eq!(popovers::checked_url("mailto:a@b.c")?, "mailto:a@b.c");
    popovers::apply_dialog(&mut app, d, true)?;
    assert_eq!(link(&app), None);
    Ok(())
}

#[test]
fn background_dialog_fills_one_or_all_slides_and_resets() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    app.perform_action(ActionId::NewSlide);
    let current = app
        .session
        .deck()
        .slides()
        .iter()
        .position(|s| s.slide_id == slide_id(&app))
        .unwrap();
    let apply = |app: &mut StudioApp, mode: &str, all: bool| -> Result<()> {
        let mut d = dialog(app, ActionId::FormatBackground)?;
        set(&mut d, "mode", mode);
        set(&mut d, "color1", "#112233");
        popovers::apply_dialog(app, d, all)
    };
    apply(&mut app, "0", false)?;
    assert!(slide_xml(&app, current).contains("112233"));
    assert!(!slide_xml(&app, 1 - current).contains("112233"));
    apply(&mut app, "1", false)?;
    assert!(slide_xml(&app, current).contains("gradFill"));
    apply(&mut app, "2", false)?;
    assert!(slide_xml(&app, current).contains("pattFill"));
    apply(&mut app, "0", true)?;
    assert!((0..2).all(|i| slide_xml(&app, i).contains("112233")));
    apply(&mut app, "3", false)?;
    assert!(!slide_xml(&app, current).contains("<p:bg>"));
    Ok(())
}

#[test]
fn template_dialog_fills_slides_and_notes() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let id = rect_with(&mut app, "Hello {{client}}")?;
    let notes = PptxEdit::SetNotes {
        slide_id: slide_id(&app),
        body: plain("Call {{client}}"),
    };
    app.session.apply_edits(&[notes], &Default::default())?;
    assert_eq!(
        popovers::template_keys(app.session.deck()).get("client"),
        Some(&2)
    );
    let mut d = dialog(&mut app, ActionId::FillTemplate)?;
    set(&mut d, "client", "ACME");
    popovers::apply_dialog(&mut app, d, false)?;
    assert_eq!(body_of(&app, id).paragraphs[0].runs[0].text, "Hello ACME");
    let notes = app.session.deck().notes(slide_id(&app))?.unwrap().body;
    assert!(notes.paragraphs[0]
        .runs
        .iter()
        .map(|r| r.text.as_str())
        .collect::<String>()
        .contains("ACME"));
    assert!(popovers::template_keys(app.session.deck()).is_empty());
    Ok(())
}

#[test]
fn markdown_dialog_imports_slides() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let before = app.session.deck().slides().len();
    let mut d = dialog(&mut app, ActionId::ImportMarkdown)?;
    set(
        &mut d,
        "text",
        "# Plan\n\n- Ship\n\n# Review\n\nNotes here\n",
    );
    popovers::apply_dialog(&mut app, d, false)?;
    let slides = app.session.deck().slides();
    assert_eq!(slides.len(), before + 2);
    assert_eq!(slides[before].title.as_deref(), Some("Plan"));
    Ok(())
}

#[test]
fn drawer_walks_by_keyboard_and_new_patches_apply() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let id = rect_with(&mut app, "Body")?;
    app.perform_action(ActionId::ToggleFormatDrawer);
    app.render_pixel_rgba(AREA, (9, 18)).unwrap();
    let press = |app: &mut StudioApp, code: KeyCode| {
        handle_event(
            app,
            Event::Key(KeyEvent::new(code, KeyModifiers::NONE)),
            AREA,
        );
    };
    // Header and section headings are skipped: Down lands on Font, then B.
    press(&mut app, KeyCode::Down);
    assert_eq!(app.ui.format_focus, 2);
    press(&mut app, KeyCode::Right);
    assert!(body_of(&app, id).paragraphs[0].runs[0]
        .style
        .latin
        .is_some());
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        body_of(&app, id).paragraphs[0].runs[0].style.bold,
        Some(true)
    );
    press(&mut app, KeyCode::Esc);
    assert!(app.right_drawer.is_none());

    for patch in [
        TextFormatPatch::Strikethrough(true),
        TextFormatPatch::Numbering(true),
        TextFormatPatch::Align(TextAlign::Justified),
        TextFormatPatch::LineSpacingPct(150_000),
    ] {
        apply_text_format(&mut app, patch)?;
    }
    let body = body_of(&app, id);
    let (para, run) = (&body.paragraphs[0].style, &body.paragraphs[0].runs[0].style);
    assert_eq!(run.strike.as_deref(), Some("sngStrike"));
    assert_eq!(para.align, Some(TextAlign::Justified));
    assert_eq!(para.line_spacing, Some(TextSpacing::Percent(150_000)));
    assert!(para.bullet.is_some());
    apply_text_format(&mut app, TextFormatPatch::ClearFormatting)?;
    let run = body_of(&app, id).paragraphs[0].runs[0].style.clone();
    assert_eq!((run.bold, run.strike), (None, None));
    assert!(apply_text_format(&mut app, TextFormatPatch::LineSpacingPct(1)).is_err());

    apply_shape_format(&mut app, ShapeFormatPatch::Preset("roundRect".into()))?;
    apply_shape_format(&mut app, ShapeFormatPatch::Dash("dash".into()))?;
    let ShapeKind::Shape { geom, line, .. } = shape(&app, id) else {
        panic!()
    };
    assert!(matches!(geom, Some(ShapeGeom::Preset { name, .. }) if name == "roundRect"));
    assert_eq!(line.and_then(|l| l.dash).as_deref(), Some("dash"));
    assert!(apply_shape_format(
        &mut app,
        ShapeFormatPatch::Preset("straightConnector1".into())
    )
    .is_err());

    popovers::table_grid_insert(&mut app, 2, 2)?;
    apply_table_format(
        &mut app,
        TableFormatPatch::CellFill(popovers::color_fill("#112233", 1.).unwrap()),
    )?;
    apply_table_format(&mut app, TableFormatPatch::BandRows(true))?;
    let (_, table) = app.session.deck().tables(slide_id(&app))?.remove(0);
    assert!(table.band_row);
    let filled = table
        .rows
        .iter()
        .flat_map(|r| &r.cells)
        .filter(|c| format!("{:?}", c.fill).contains("[17, 34, 51]"));
    assert!(filled.count() >= 1);
    assert!(apply_table_format(&mut app, TableFormatPatch::StyleId("bad".into())).is_err());
    Ok(())
}

#[test]
fn catalogs_cover_shapes_theme_colors_and_fonts() -> Result<()> {
    let presets: std::collections::BTreeSet<_> =
        popovers::SHAPE_GALLERY.iter().map(|s| s.preset).collect();
    assert!(presets.len() >= 36);
    let categories: std::collections::BTreeSet<_> =
        popovers::SHAPE_GALLERY.iter().map(|s| s.category).collect();
    assert!(categories.len() >= 5);
    let app = StudioApp::blank(false, false)?;
    let theme = popovers::theme_colors(app.session.deck());
    assert!(theme.iter().any(|(k, _)| k == "accent1"));
    assert!(theme.iter().any(|(k, _)| k == "accent1 +80%"));
    let fonts = popovers::filtered_fonts(None, "ARI");
    assert!(!fonts.is_empty() && fonts.iter().all(|f| f.to_lowercase().contains("ari")));
    Ok(())
}

#[test]
fn export_dialog_ranges_hidden_paper_and_real_html_svg() -> Result<()> {
    let dir = tempdir()?;
    let mut app = StudioApp::blank(false, false)?;
    for _ in 0..3 {
        app.perform_action(ActionId::NewSlide);
    }
    let ids: Vec<u32> = app
        .session
        .deck()
        .slides()
        .iter()
        .map(|s| s.slide_id)
        .collect();
    let deck = app.session.deck();
    assert_eq!(
        export_dialog::parse_slide_range(deck, "1,3-4")?,
        Some(vec![ids[0], ids[2], ids[3]])
    );
    assert_eq!(export_dialog::parse_slide_range(deck, " ")?, None);
    for bad in ["0", "5", "4-2", "x", ","] {
        assert!(
            export_dialog::parse_slide_range(deck, bad).is_err(),
            "{bad}"
        );
    }
    let hide = PptxEdit::SetSlideHidden {
        slide_id: ids[2],
        hidden: true,
    };
    app.session.apply_edits(&[hide], &Default::default())?;

    let ctrl = |app: &mut StudioApp, c: char| {
        export_dialog::key(app, KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
    };
    let typed = |app: &mut StudioApp, text: &str| {
        export_dialog::handle_event(app, &Event::Paste(text.into()));
    };
    export_dialog::open(&mut app, ActionId::ExportPdf);
    ctrl(&mut app, 'k');
    ctrl(&mut app, 'p');
    ctrl(&mut app, 'l');
    ctrl(&mut app, 'r');
    typed(&mut app, "1,3-4");
    export_dialog::key(&mut app, KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    let EditMode::Export(state) = &app.ui.edit_mode else {
        panic!("no export dialog")
    };
    let options = export_dialog::export_options(app.session.deck(), state)?;
    assert!(options.skip_hidden && options.landscape);
    assert_eq!(
        (options.paper_size, options.layout),
        (PaperSize::A4, PdfLayout::Handout3)
    );
    assert_eq!(options.slide_ids, Some(vec![ids[0], ids[2], ids[3]]));
    assert!(state.output_path.is_empty());

    let html = dir.path().join("deck.html");
    let svg = dir.path().join("deck-svg");
    for (action, out) in [(ActionId::ExportHtml, &html), (ActionId::ExportSvg, &svg)] {
        export_dialog::open(&mut app, action);
        ctrl(&mut app, 'k');
        ctrl(&mut app, 'r');
        typed(&mut app, "1,3-4");
        ctrl(&mut app, 'r');
        typed(&mut app, &out.to_string_lossy());
        export_dialog::key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            matches!(app.ui.edit_mode, EditMode::Normal),
            "{action:?} stayed open"
        );
    }
    assert!(fs::read_to_string(&html)?.contains("<svg"));
    let svgs = fs::read_dir(&svg)?.filter(|e| {
        e.as_ref()
            .is_ok_and(|e| e.path().extension().is_some_and(|x| x == "svg"))
    });
    assert_eq!(svgs.count(), 2, "slides 1 and 4; 3 is hidden");

    app.read_only = true;
    export_dialog::open(&mut app, ActionId::ExportHtml);
    export_dialog::key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let EditMode::Export(state) = &app.ui.edit_mode else {
        panic!("read-only export closed the dialog")
    };
    assert!(state
        .status_msg
        .as_deref()
        .is_some_and(|m| m.contains("read-only")));
    Ok(())
}
