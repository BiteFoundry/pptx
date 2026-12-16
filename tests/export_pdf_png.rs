use anyhow::Result;
use bitefoundry_pptx::*;
use pptx_cli::{
    export::*,
    ops::chart_workbook,
    studio::{export_dialog, input, ActionId, EditMode, StudioApp, StudioHit},
};
use ratatui::{
    crossterm::event::{
        Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    },
    layout::Rect,
};
use std::{fs, io::Cursor};

fn apply(deck: &PptxDeck, edits: &[PptxEdit]) -> Result<PptxDeck> {
    let (patch, _) = deck.apply_edits(edits, &Default::default())?;
    Ok(PptxDeck::from_bytes(
        deck.save_patched_to_bytes(&patch)?,
        Default::default(),
    )?)
}

const SCRIPT: &str = r"# Quarterly report
---
## Slide 1: Sales
- Team
  - Seoul

| Q1 | Q2 |
|:---|---:|
| 42 | A \| B |

> **Notes:** Welcome
> Second line
---
## Summary
- Closing
> Notes: Questions
";

#[test]
fn markdown_inline_styles_and_comments() -> Result<()> {
    let base = PptxDeck::blank()?;
    let markdown="# **한글**(괄호)\n<!-- an\nignored heading -->\n<div>**굵게**, *기울임* `code` [링크](https://example.org/) <b>진하게</b> <i>이탤릭</i><span>끝</span></div><!-- hidden -->\n- [x] 완료 <!-- unclosed\n- [ ] 다음";
    let deck = apply(&base, &import_markdown_edits(&base, markdown)?)?;
    let nodes = deck.shapes(deck.slides()[1].slide_id)?;
    let bodies: Vec<_> = nodes
        .iter()
        .filter_map(|s| match &s.kind {
            ShapeKind::Shape { text: Some(t), .. } => Some(t),
            _ => None,
        })
        .collect();
    let title = &bodies[0].paragraphs[0].runs;
    assert_eq!(title[0].text, "한글");
    assert_eq!(title[0].style.bold, Some(true));
    assert_eq!(title[1].text, "(괄호)");
    let paragraphs = &bodies[1].paragraphs;
    let runs = &paragraphs[0].runs;
    let run = |s: &str| runs.iter().find(|r| r.text == s).unwrap();
    assert_eq!(run("굵게").style.bold, Some(true));
    assert_eq!(run("진하게").style.bold, Some(true));
    assert_eq!(run("기울임").style.italic, Some(true));
    assert_eq!(run("이탤릭").style.italic, Some(true));
    assert_eq!(run("code").style.latin.as_deref(), Some("Consolas"));
    assert_eq!(
        run("링크").hyperlink,
        Some(HyperlinkAction::External("https://example.org/".into()))
    );
    let text: Vec<String> = paragraphs
        .iter()
        .map(|p| p.runs.iter().map(|r| r.text.as_str()).collect())
        .collect();
    assert_eq!(
        text,
        ["굵게, 기울임 code 링크 진하게 이탤릭끝", "☑ 완료", "☐ 다음"]
    );
    Ok(())
}

#[test]
fn png_rejects_unsafe_dpi_before_output() -> Result<()> {
    let base = PptxDeck::blank()?;
    let dir = tempfile::tempdir()?;
    let dst = dir.path().join("out.png");
    for dpi in [0, 601, u32::MAX] {
        assert!(export_pngs(
            &base,
            &dst,
            &ExportOptions {
                dpi,
                ..Default::default()
            }
        )
        .is_err());
        assert!(!dst.exists());
    }
    Ok(())
}

#[test]
fn markdown_script_round_trip() -> Result<()> {
    let base = PptxDeck::blank()?;
    let deck = apply(&base, &import_markdown_edits(&base, SCRIPT)?)?;
    assert_eq!(deck.slides().len(), 3);
    let ids: Vec<_> = deck.slides()[1..].iter().map(|s| s.slide_id).collect();
    let opts = ExportOptions {
        slide_ids: Some(ids.clone()),
        ..Default::default()
    };
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("script.md");
    let script = export_markdown(&deck, Some(&path), &opts)?;
    assert_eq!(script.markdown, fs::read_to_string(&path)?);
    assert_eq!(script.slides, 2);
    for expected in [
        "# Quarterly report",
        "## Slide 2: Sales",
        "- Team\n  - Seoul",
        "| Q1 | Q2 |",
        r"| 42 | A \| B |",
        "> **Notes:** Welcome\n> Second line",
        "> **Notes:** Questions",
    ] {
        assert!(
            script.markdown.contains(expected),
            "{expected:?} missing from {}",
            script.markdown
        );
    }
    assert!(export_markdown(&base, Some(&path), &opts).is_err());
    assert!(export_markdown(&deck, Some(&path), &opts).is_err());
    assert_eq!(fs::read_to_string(&path)?, script.markdown);
    let edits = import_markdown_edits(&base, &script.markdown)?;
    let roundtrip = apply(&base, &edits)?;
    assert_eq!(roundtrip.slides()[1].title.as_deref(), Some("Sales"));
    assert_eq!(
        roundtrip.tables(ids[0])?[0].1.rows[1].cells[1]
            .text
            .paragraphs[0]
            .runs[0]
            .text,
        "A | B"
    );
    assert_eq!(roundtrip.notes(ids[0])?.unwrap().body.paragraphs.len(), 2);
    assert_eq!(
        export_markdown(&roundtrip, None, &opts)?.markdown,
        script.markdown
    );
    Ok(())
}

fn frame(x: i64, y: i64) -> Transform2D {
    Transform2D {
        off_x: x * 12700,
        off_y: y * 12700,
        ext_cx: 180 * 12700,
        ext_cy: 130 * 12700,
        ..Default::default()
    }
}

fn rich_deck() -> Result<(PptxDeck, Vec<u8>)> {
    let base = PptxDeck::blank()?;
    let mut edits = import_markdown_edits(&base, SCRIPT)?;
    let slide_id = base.slides()[0].slide_id;
    for (n, path) in [None, Some("circle".into())].into_iter().enumerate() {
        edits.push(PptxEdit::AddShape {
            slide_id,
            shape: Box::new(ShapeNode {
                id: 0,
                name: "Gradient".into(),
                alt_title: None,
                alt_desc: None,
                placeholder: None,
                raw_xfrm: Some(frame(50 + n as i64 * 210, 50)),
                effective_xfrm: None,
                xml_span: Default::default(),
                style: None,
                locks: Default::default(),
                kind: ShapeKind::Shape {
                    geom: Some(ShapeGeom::Preset {
                        name: "ellipse".into(),
                        av_lst: vec![],
                    }),
                    fill: FillSpec::Gradient {
                        stops: vec![
                            (0, ColorSpec::Srgb([20, 65, 200], vec![])),
                            (100000, ColorSpec::Srgb([40, 180, 50], vec![])),
                        ],
                        angle_60k: None,
                        path,
                    },
                    line: Some(Box::new(LineSpec {
                        dash: Some("dash".into()),
                        cap: Some("rnd".into()),
                        ..Default::default()
                    })),
                    effects: Default::default(),
                    text: None,
                },
            }),
        });
    }
    let mut jpeg = Vec::new();
    for (n, format) in [image::ImageFormat::Jpeg, image::ImageFormat::Png]
        .into_iter()
        .enumerate()
    {
        let mut buf = Cursor::new(Vec::new());
        image::RgbImage::from_pixel(12, 8, image::Rgb([30, 120, 190]))
            .write_to(&mut buf, format)?;
        let bytes = buf.into_inner();
        if n == 0 {
            jpeg = bytes.clone();
        }
        edits.push(PptxEdit::AddPicture {
            slide_id,
            bytes,
            xfrm: frame(50 + n as i64 * 210, 230),
            alt_desc: None,
            svg_bytes: None,
            alt_title: None,
            crop: None,
            effects: Default::default(),
        });
    }
    let series = vec![ChartSeriesData {
        name: "Sales".into(),
        categories: vec!["Jan".into(), "Feb".into()],
        values: vec![Some(2.), Some(4.)],
        x_values: vec![],
        color: None,
        ..Default::default()
    }];
    edits.push(PptxEdit::UpsertChart {
        slide_id,
        shape_id: None,
        xfrm: Some(frame(470, 50)),
        payload: Box::new(ChartEditPayload {
            kind: Some(ChartKind::Col),
            grouping: Some(ChartGrouping::Clustered),
            title: Some("Revenue".into()),
            workbook_bytes: Some(chart_workbook(&base, None, ChartKind::Col, &series)?),
            series: Some(series),
            ..Default::default()
        }),
    });
    let deck = apply(&base, &edits)?;
    let src = deck.slides()[1].slide_id;
    let dst = deck.slides()[2].slide_id;
    let link = |shape_id, action| PptxEdit::SetHyperlink {
        slide_id: src,
        shape_id,
        paragraph: 0,
        run: 0,
        action: Some(action),
    };
    let result = apply(
        &deck,
        &[
            link(2, HyperlinkAction::External("https://example.org/".into())),
            link(
                3,
                HyperlinkAction::SlideJump {
                    rel_id: String::new(),
                    target_slide_id: dst,
                },
            ),
            PptxEdit::MoveResizeRotateShape {
                slide_id: src,
                shape_id: 2,
                xfrm: Transform2D {
                    rot_60k: 15 * 60000,
                    ..frame(80, 50)
                },
            },
        ],
    )?;
    Ok((result, jpeg))
}

#[test]
fn vector_pdf_layouts_links_and_jpeg() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("out.pdf");
    let fixture = PptxDeck::open("tests/fixtures/deck_kr.pptx")?;
    let (rich, jpeg) = rich_deck()?;
    assert!(export_markdown(&rich, None, &Default::default())?
        .markdown
        .contains("Chart (Col): Revenue"));
    for (deck, synthetic) in [(&fixture, false), (&rich, true)] {
        for (layout, n) in [
            (PdfLayout::Deck, 1),
            (PdfLayout::Notes, 1),
            (PdfLayout::Handout4, 4),
            (PdfLayout::Handout2, 2),
            (PdfLayout::Handout6, 6),
        ] {
            let result = export_pdf(
                deck,
                &path,
                &ExportOptions {
                    layout,
                    overwrite: true,
                    ..Default::default()
                },
            )?;
            let pdf = fs::read(&path)?;
            let content = String::from_utf8_lossy(&pdf);
            assert!(pdf.starts_with(b"%PDF-"));
            assert_eq!(pdf.len(), result.bytes);
            assert_eq!(result.pages, deck.slides().len().div_ceil(n));
            assert_eq!(content.matches("/Type/Page/").count(), result.pages);
            let media_box = if layout == PdfLayout::Deck {
                "/MediaBox[0 0 960 540]"
            } else {
                "/MediaBox[0 0 612 792]"
            };
            assert_eq!(content.matches(media_box).count(), result.pages);
            assert!(content.contains("/Outlines") && content.contains("/ToUnicode"));
            assert_eq!(content.matches("/Title").count(), deck.slides().len());
            if synthetic {
                assert!(
                    content.contains("/DCTDecode") && pdf.windows(jpeg.len()).any(|b| b == jpeg)
                );
                assert!(content.contains("/ShadingType 2") && content.contains("/ShadingType 3"));
                assert!(content.contains("https://example.org/"));
                // Each outline and the internal jump carry a destination.
                assert!(content.matches("/Dest ").count() > deck.slides().len());
                assert!(content.matches("/Subtype/Link").count() >= 2);
            }
            assert!(export_pdf(deck, &path, &ExportOptions::default()).is_err());
            assert_eq!(pdf, fs::read(&path)?);
        }
    }
    Ok(())
}

#[test]
fn selected_slides_report_only_relevant_font_substitutions() -> Result<()> {
    let base = PptxDeck::blank()?;
    let mut edits = import_markdown_edits(&base, "# Test\n- Sample")?;
    let family = "Missing PDF Test Family";
    for edit in &mut edits {
        if let PptxEdit::SetText { text, .. } = edit {
            text.paragraphs[0].runs[0].style.latin = Some(family.into());
        }
    }
    let deck = apply(&base, &edits)?;
    let dir = tempfile::tempdir()?;
    for (i, slide) in deck.slides().iter().enumerate() {
        let opts = ExportOptions {
            slide_ids: Some(vec![slide.slide_id]),
            overwrite: true,
            ..Default::default()
        };
        let result = export_pdf(&deck, &dir.path().join("one.pdf"), &opts)?;
        assert_eq!(result.pages, 1);
        assert_eq!(result.substituted_fonts.iter().any(|s| s == family), i == 1);
    }
    Ok(())
}

#[test]
fn png_preflight_overwrite_and_single_selection() -> Result<()> {
    let deck = PptxDeck::open("tests/fixtures/deck_kr.pptx")?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("slides");
    fs::create_dir(&dir)?;
    let existing = dir.join("slide-002.png");
    fs::write(&existing, b"original")?;
    assert!(export_pngs(&deck, &dir, &Default::default()).is_err());
    assert_eq!(fs::read(&existing)?, b"original");
    assert_eq!(fs::read_dir(&dir)?.count(), 1);
    let first = dir.join("slide-001.png");
    fs::hard_link(&existing, &first)?;
    let options = ExportOptions {
        overwrite: true,
        ..Default::default()
    };
    assert!(export_pngs(&deck, &dir, &options).is_err());
    assert_eq!(fs::read(&existing)?, b"original");
    fs::remove_file(&first)?;
    let result = export_pngs(&deck, &dir, &options)?;
    assert_eq!(result.dpi, 150);
    assert_eq!(result.files.len(), deck.slides().len());
    let size = &deck.summary().slide_size;
    let px = |v: i64| (v as f64 / 914400. * 150.).round() as u32;
    for path in result.files {
        let bytes = fs::read(path)?;
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        let img = image::load_from_memory(&bytes)?;
        assert_eq!(
            (img.width(), img.height()),
            (px(size.cx_emu), px(size.cy_emu))
        );
    }
    let single = temp.path().join("one.png");
    let opts = ExportOptions {
        slide_ids: Some(vec![deck.slides()[1].slide_id]),
        dpi: 96,
        ..Default::default()
    };
    assert_eq!(
        export_pngs(&deck, &single, &opts)?.files,
        std::slice::from_ref(&single)
    );
    assert!(single.is_file());
    Ok(())
}

#[test]
fn studio_export_keyboard_and_paint() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let area = Rect::new(0, 0, 100, 30);
    let key = |app: &mut StudioApp, code, mods| {
        input::handle_event(app, Event::Key(KeyEvent::new(code, mods)), area)
    };
    use KeyCode::*;
    for dark in [true, false] {
        app.ui.dark = dark;
        app.ui.ko = dark;
        key(&mut app, Char('p'), KeyModifiers::CONTROL);
        let (_, _, pixels) = app.render_pixel_rgba(area, (8, 16)).unwrap();
        assert!(pixels.iter().any(|&c| c != 0));
        let EditMode::Export(state) = &app.ui.edit_mode else {
            panic!()
        };
        assert_eq!(state.format_idx, 3);
        assert_eq!(
            export_dialog::title(state, dark),
            if dark {
                "OS 인쇄 스풀러로 전송"
            } else {
                "Send to OS Print Spooler"
            }
        );
        let path = app
            .hits
            .find_rect(|h| *h == StudioHit::ModalItem(0))
            .unwrap();
        let click = Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: path.x,
            row: path.y,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(
            input::handle_event(&mut app, click, area),
            input::InputOutcome::Base
        );
        for code in [Tab, Down, Right] {
            key(&mut app, code, KeyModifiers::NONE);
        }
        key(&mut app, Char('o'), KeyModifiers::CONTROL);
        let EditMode::Export(state) = &app.ui.edit_mode else {
            panic!()
        };
        assert_eq!(
            (state.format_idx, state.layout, state.dpi, state.overwrite),
            (1, PdfLayout::Notes, 300, true)
        );
        key(&mut app, Esc, KeyModifiers::NONE);
        assert!(matches!(app.ui.edit_mode, EditMode::Normal));
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("fallback.pdf");
    app.perform_action(ActionId::PrintDeck);
    for ch in path.to_str().unwrap().chars() {
        key(&mut app, Char(ch), KeyModifiers::NONE);
    }
    key(&mut app, Char('s'), KeyModifiers::CONTROL);
    assert!(matches!(app.ui.edit_mode, EditMode::Normal));
    assert!(fs::read(&path)?.starts_with(b"%PDF-"));
    app.perform_action(ActionId::ExportMarkdown);
    let md = dir.path().join("deck.md");
    input::handle_event(&mut app, Event::Paste(md.display().to_string()), area);
    key(&mut app, Enter, KeyModifiers::NONE);
    assert!(matches!(app.ui.edit_mode, EditMode::Normal));
    assert!(fs::read_to_string(md)?.contains("## Slide 1:"));
    Ok(())
}
