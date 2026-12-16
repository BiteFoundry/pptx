//! Markdown export of formatting, lists, pictures, charts, diagrams, merged
//! cells, review comments, sections and hidden slides, and the import side.
use anyhow::Result;
use bitefoundry_pptx::{xml_util::REL_DIAGRAM_DATA, *};
use pptx_cli::{export::*, ops::chart_workbook};
use std::io::Cursor;

const SLIDE: &str = "ppt/slides/slide1.xml";

fn apply(deck: &PptxDeck, edits: &[PptxEdit]) -> Result<PptxDeck> {
    let (patch, _) = deck.apply_edits(edits, &Default::default())?;
    Ok(PptxDeck::from_bytes(
        deck.save_patched_to_bytes(&patch)?,
        Default::default(),
    )?)
}

fn import(markdown: &str) -> Result<PptxDeck> {
    let base = PptxDeck::blank()?;
    apply(&base, &import_markdown_edits(&base, markdown)?)
}

fn markdown(deck: &PptxDeck) -> Result<String> {
    Ok(export_markdown(deck, None, &Default::default())?.markdown)
}

/// The text bodies of a slide, title first.
fn bodies(deck: &PptxDeck, slide_id: u32) -> Result<Vec<TextBody>> {
    Ok(deck
        .shapes(slide_id)?
        .into_iter()
        .filter_map(|s| match s.kind {
            ShapeKind::Shape { text: Some(t), .. } => Some(*t),
            _ => None,
        })
        .collect())
}

fn text(p: &TextParagraph) -> String {
    p.runs.iter().map(|r| r.text.as_str()).collect()
}

fn run(text: &str, style: impl FnOnce(&mut TextRun)) -> TextRun {
    let mut run = TextRun {
        text: text.into(),
        ..Default::default()
    };
    style(&mut run);
    run
}

fn png() -> Result<Vec<u8>> {
    let mut buf = Cursor::new(Vec::new());
    image::RgbImage::from_pixel(4, 4, image::Rgb([30, 120, 190]))
        .write_to(&mut buf, image::ImageFormat::Png)?;
    Ok(buf.into_inner())
}

fn frame() -> Transform2D {
    Transform2D {
        off_x: 914400,
        off_y: 914400,
        ext_cx: 1828800,
        ext_cy: 914400,
        ..Default::default()
    }
}

/// A blank deck whose first slide gains the shapes `build` returns.
fn synthetic(build: impl FnOnce(&mut WorkingParts<'_>) -> String) -> Result<PptxDeck> {
    let deck = PptxDeck::blank()?;
    let mut parts = WorkingParts::new(deck.package());
    let content = build(&mut parts);
    let xml = parts
        .read_utf8(SLIDE)?
        .replace("</p:spTree>", &format!("{content}</p:spTree>"));
    parts.stage(SLIDE, xml);
    let patch = parts.into_patch_and_replay(false)?.0;
    Ok(PptxDeck::from_bytes(
        deck.package().save_patched_to_bytes(&patch)?,
        Default::default(),
    )?)
}

const XFRM: &str = r#"<a:xfrm><a:off x="0" y="0"/><a:ext cx="914400" cy="457200"/></a:xfrm>"#;

fn text_shape(id: u32, text: &str) -> String {
    format!(
        r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="Box {id}"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>
        <p:spPr>{XFRM}<a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr>
        <p:txBody><a:bodyPr/><a:p><a:r><a:t>{text}</a:t></a:r></a:p></p:txBody></p:sp>"#
    )
}

fn connector(id: u32, ends: &str) -> String {
    format!(
        r#"<p:cxnSp><p:nvCxnSpPr><p:cNvPr id="{id}" name="Connector {id}"/><p:cNvCxnSpPr>{ends}</p:cNvCxnSpPr><p:nvPr/></p:nvCxnSpPr>
        <p:spPr>{XFRM}<a:prstGeom prst="straightConnector1"><a:avLst/></a:prstGeom></p:spPr></p:cxnSp>"#
    )
}

fn graphic_frame(id: u32, name: &str, uri: &str, data: &str) -> String {
    format!(
        r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="{id}" name="{name}"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr>
        <p:xfrm><a:off x="0" y="0"/><a:ext cx="914400" cy="914400"/></p:xfrm>
        <a:graphic><a:graphicData uri="{uri}">{data}</a:graphicData></a:graphic></p:graphicFrame>"#
    )
}

fn dgm_point(id: &str, text: &str) -> String {
    format!(
        r#"<dgm:pt modelId="{id}"><dgm:t><a:bodyPr/><a:p><a:r><a:t>{text}</a:t></a:r></a:p></dgm:t></dgm:pt>"#
    )
}

#[test]
fn inline_formatting_exports_and_reimports() -> Result<()> {
    let deck = import("# Deck\n---\n## Slide 1: Format\n- x\n---\n## Slide 2: Target\n- y")?;
    let (format, target) = (deck.slides()[1].slide_id, deck.slides()[2].slide_id);
    let body = deck
        .shapes(format)?
        .into_iter()
        .find(|s| s.placeholder.as_ref().is_some_and(|p| p.kind == "body"))
        .unwrap()
        .id;
    let runs = vec![
        run("Plain ", |_| {}),
        run("bold", |r| r.style.bold = Some(true)),
        run(" and ", |_| {}),
        run("italic", |r| r.style.italic = Some(true)),
        run(", ", |_| {}),
        run("both", |r| {
            (r.style.bold, r.style.italic) = (Some(true), Some(true))
        }),
        run(", ", |_| {}),
        run("struck", |r| r.style.strike = Some("sngStrike".into())),
        run(", ", |r| r.style.strike = Some("noStrike".into())),
        run("code", |r| r.style.latin = Some("Courier New".into())),
        run(", 2 * 3 ", |_| {}),
        run("site", |r| {
            r.hyperlink = Some(HyperlinkAction::External("https://example.com/(x)".into()))
        }),
        run(" ", |_| {}),
        run("jump", |r| {
            r.hyperlink = Some(HyperlinkAction::SlideJump {
                rel_id: String::new(),
                target_slide_id: target,
            })
        }),
        run(" bold ", |r| r.style.bold = Some(true)),
        run("space ", |r| r.style.bold = Some(true)),
        run("end", |_| {}),
    ];
    let deck = apply(
        &deck,
        &[PptxEdit::SetText {
            slide_id: format,
            shape_id: body,
            text: TextBody {
                paragraphs: vec![TextParagraph {
                    runs,
                    ..Default::default()
                }],
                ..Default::default()
            },
        }],
    )?;
    let md = markdown(&deck)?;
    let line = "- Plain **bold** and *italic*, ***both***, ~~struck~~, `code`, 2 \\* 3 \
                [site](https://example.com/%28x%29) [jump](#slide-3) **bold space** end\n";
    assert!(md.contains(line), "{md}");

    let back = import(&md)?;
    let slide = back
        .slides()
        .iter()
        .find(|s| s.title.as_deref() == Some("Format"));
    let paras = &bodies(&back, slide.unwrap().slide_id)?[1].paragraphs;
    assert_eq!(
        text(&paras[0]),
        "Plain bold and italic, both, struck, code, 2 * 3 site jump bold space end"
    );
    let find = |s: &str| paras[0].runs.iter().find(|r| r.text == s).unwrap();
    assert_eq!(find("bold").style.bold, Some(true));
    assert_eq!(find("italic").style.italic, Some(true));
    let both = &find("both").style;
    assert_eq!((both.bold, both.italic), (Some(true), Some(true)));
    assert_eq!(find("struck").style.strike.as_deref(), Some("sngStrike"));
    assert_eq!(find("code").style.latin.as_deref(), Some("Consolas"));
    assert_eq!(
        find("site").hyperlink,
        Some(HyperlinkAction::External(
            "https://example.com/%28x%29".into()
        ))
    );
    assert!(find("jump").hyperlink.is_some());
    assert_eq!(find("bold space").style.bold, Some(true));
    Ok(())
}

#[test]
fn numbered_lists_nest_restart_and_keep_start() -> Result<()> {
    let steps = "1. One\n2. Two\n  1. Sub one\n  2. Sub two\n3. Three\n- Aside\n1. Again\n";
    let deck = import(&format!(
        "## Slide 1: Steps\n{steps}---\n## Slide 2: Later\n3. Third\n4. Fourth\n"
    ))?;
    let paras = &bodies(&deck, deck.slides()[1].slide_id)?[1].paragraphs;
    assert_eq!(
        paras[2].style.bullet,
        Some(BulletSpec::AutoNum {
            scheme: "arabicPeriod".into(),
            start_at: 1
        })
    );
    assert_eq!(paras[2].level, 1);
    assert_eq!(paras[5].style.bullet, Some(BulletSpec::Char("•".into())));
    let md = markdown(&deck)?;
    assert!(
        md.contains(&format!("## Slide 2: Steps\n\n{steps}")),
        "{md}"
    );
    assert!(md.contains("3. Third\n4. Fourth\n"), "{md}");
    Ok(())
}

#[test]
fn pictures_and_media_carry_alt_text() -> Result<()> {
    let base = PptxDeck::blank()?;
    let slide_id = base.slides()[0].slide_id;
    let picture = |alt_desc: Option<&str>| -> Result<PptxEdit> {
        Ok(PptxEdit::AddPicture {
            slide_id,
            bytes: png()?,
            svg_bytes: None,
            xfrm: frame(),
            alt_title: None,
            alt_desc: alt_desc.map(Into::into),
            crop: None,
            effects: Default::default(),
        })
    };
    let video = PptxEdit::AddMedia {
        slide_id,
        xfrm: frame(),
        media: MediaInput {
            kind: MediaKind::Video,
            bytes: b"\0\0\0\x18ftypmp42".to_vec(),
            mime: Some("video/mp4".into()),
            poster: png()?,
            name: Some("clip.mp4".into()),
        },
    };
    let deck = apply(
        &base,
        &[picture(Some("Revenue [Q4] chart"))?, picture(None)?, video],
    )?;
    let md = markdown(&deck)?;
    let images: Vec<_> = md.lines().filter(|l| l.starts_with("- ![")).collect();
    assert_eq!(images.len(), 3, "{md}");
    assert!(images[0].starts_with(r"- ![Revenue \[Q4\] chart](") && images[0].ends_with(".png)"));
    let name = &deck.shapes(slide_id)?[1].name;
    assert!(images[1].starts_with(&format!("- ![{name}](")), "{md}");
    assert!(images[2].contains(" (video)]("), "{md}");

    let back = import(&format!("## Slide 1: Pictures\n{}", images[0]))?;
    let para = &bodies(&back, back.slides()[1].slide_id)?[1].paragraphs[0];
    assert_eq!(text(para), "Revenue [Q4] chart");
    assert!(para.runs.iter().all(|r| r.hyperlink.is_none()));
    Ok(())
}

#[test]
fn charts_keep_header_and_emit_data_tables() -> Result<()> {
    let base = PptxDeck::blank()?;
    let slide_id = base.slides()[0].slide_id;
    let series = |name: &str, categories: &[&str], values: &[f64], x: &[f64]| ChartSeriesData {
        name: name.into(),
        categories: categories.iter().map(|s| s.to_string()).collect(),
        values: values.iter().copied().map(Some).collect(),
        x_values: x.iter().copied().map(Some).collect(),
        ..Default::default()
    };
    let chart = |kind, title: &str, series: Vec<ChartSeriesData>| -> Result<PptxEdit> {
        Ok(PptxEdit::UpsertChart {
            slide_id,
            shape_id: None,
            xfrm: Some(frame()),
            payload: Box::new(ChartEditPayload {
                kind: Some(kind),
                title: Some(title.into()),
                workbook_bytes: Some(chart_workbook(&base, None, kind, &series)?),
                series: Some(series),
                ..Default::default()
            }),
        })
    };
    let quarters = ["Q1", "Q2", "Q3"];
    let deck = apply(
        &base,
        &[
            chart(
                ChartKind::Col,
                "Renewals",
                vec![
                    series("Sales", &quarters, &[94., 2.5, 10.], &[]),
                    series("Costs", &quarters, &[40., 41.25, 0.], &[]),
                ],
            )?,
            chart(
                ChartKind::Scatter,
                "Fit",
                vec![series("Y", &[], &[3.5, 4.], &[1., 2.])],
            )?,
        ],
    )?;
    let md = markdown(&deck)?;
    let column = "- Chart (Col): Renewals\n\n| Category | Sales | Costs |\n| --- | --- | --- |\n\
                  | Q1 | 94 | 40 |\n| Q2 | 2.5 | 41.25 |\n| Q3 | 10 | 0 |\n";
    assert!(md.contains(column), "{md}");
    let scatter = "- Chart (Scatter): Fit\n\n| X | Y |\n| --- | --- |\n| 1 | 3.5 |\n| 2 | 4 |\n";
    assert!(md.contains(scatter), "{md}");
    Ok(())
}

#[test]
fn diagrams_connectors_objects_and_merged_cells() -> Result<()> {
    let deck = synthetic(|parts| {
        let rid = parts
            .ensure_rel(SLIDE, REL_DIAGRAM_DATA, "../diagrams/data1.xml", false)
            .unwrap();
        let points = [
            r#"<dgm:pt modelId="0" type="doc"/>"#.to_string(),
            dgm_point("1", "Plan"),
            dgm_point("2", "Research"),
            r#"<dgm:pt modelId="3"><dgm:t><a:bodyPr/><a:p/></dgm:t></dgm:pt>"#.into(),
            dgm_point("4", "Build"),
        ]
        .concat();
        let links = [("0", "1"), ("1", "2"), ("0", "3"), ("3", "4")]
            .iter()
            .enumerate()
            .map(|(i, (src, dst))| {
                format!(r#"<dgm:cxn modelId="c{i}" srcId="{src}" destId="{dst}"/>"#)
            })
            .collect::<String>();
        parts.stage(
            "ppt/diagrams/data1.xml",
            format!(
                r#"<dgm:dataModel xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><dgm:ptLst>{points}</dgm:ptLst><dgm:cxnLst>{links}</dgm:cxnLst></dgm:dataModel>"#
            ),
        );
        [
            text_shape(2, "Start"),
            text_shape(3, "Finish"),
            connector(4, r#"<a:stCxn id="2" idx="3"/><a:endCxn id="3" idx="1"/>"#),
            connector(5, ""),
            graphic_frame(
                6,
                "Object 6",
                "http://schemas.openxmlformats.org/presentationml/2006/ole",
                r#"<p:oleObj progId="Excel.Sheet.12"/>"#,
            ),
            graphic_frame(
                7,
                "Process",
                "http://schemas.openxmlformats.org/drawingml/2006/diagram",
                &format!(
                    r#"<dgm:relIds xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" r:dm="{rid}"/>"#
                ),
            ),
        ]
        .concat()
    })?;
    let cell = |text: &str, edit: fn(&mut TableCell)| {
        let mut cell = TableCell {
            text: TextBody {
                paragraphs: vec![TextParagraph {
                    runs: vec![run(text, |r| r.style.bold = Some(text == "x"))],
                    ..Default::default()
                }],
                ..Default::default()
            },
            ..Default::default()
        };
        edit(&mut cell);
        cell
    };
    let row = |cells: Vec<TableCell>| TableRow {
        height_emu: 370840,
        cells,
    };
    let table = TableData {
        cols_emu: vec![914400; 3],
        rows: vec![
            row(vec![
                cell("Merged", |c| c.grid_span = 2),
                cell("", |c| c.h_merge = true),
                cell("C", |_| {}),
            ]),
            row(vec![
                cell("Tall", |c| c.row_span = 2),
                cell("x", |_| {}),
                cell("y", |_| {}),
            ]),
            row(vec![
                cell("", |c| c.v_merge = true),
                cell("z", |_| {}),
                cell("w", |_| {}),
            ]),
        ],
        ..Default::default()
    };
    let slide_id = deck.slides()[0].slide_id;
    let deck = apply(
        &deck,
        &[PptxEdit::SetTable {
            slide_id,
            shape_id: None,
            xfrm: Some(frame()),
            table,
        }],
    )?;
    let md = markdown(&deck)?;
    assert!(
        md.contains("- Start\n- Finish\n- Connector: Start -> Finish\n"),
        "{md}"
    );
    assert_eq!(md.matches("Connector:").count(), 1, "{md}");
    assert!(md.contains("- Embedded object: Excel.Sheet.12\n"), "{md}");
    assert!(
        md.contains("- Diagram: Process\n  - Plan\n    - Research\n  - Build\n"),
        "{md}"
    );
    let rows = "| Merged *(colspan=2)* |  | C |\n| --- | --- | --- |\n\
                | Tall *(rowspan=2)* | **x** | y |\n|  | z | w |\n";
    assert!(md.contains(rows), "{md}");
    let back = import(&md)?;
    let cells = &back.tables(back.slides()[1].slide_id)?[0].1.rows[1].cells;
    assert_eq!(cells.len(), 3);
    assert_eq!(cells[1].text.paragraphs[0].runs[0].style.bold, Some(true));
    Ok(())
}

#[test]
fn review_comments_list_replies_and_resolution() -> Result<()> {
    let deck = import("## Slide 1: Review\n- Body\n> **Notes:** Speak slowly")?;
    let slide_id = deck.slides()[1].slide_id;
    let deck = apply(
        &deck,
        &[PptxEdit::AddComment {
            slide_id,
            author: "Alice".into(),
            text: "Check the *numbers*".into(),
            anchor: CommentAnchor::Slide,
        }],
    )?;
    let id = deck.comments(slide_id)?[0].id.clone();
    let deck = apply(
        &deck,
        &[
            PptxEdit::ReplyComment {
                slide_id,
                id: id.clone(),
                author: "Bob".into(),
                text: "Fixed in v2".into(),
            },
            PptxEdit::ResolveComment {
                slide_id,
                id,
                resolved: true,
            },
        ],
    )?;
    let md = markdown(&deck)?;
    let block = "> **Notes:** Speak slowly\n\n> **Comments:**\n\
                 > - **Alice** *(resolved)*: Check the \\*numbers\\*\n> - **Bob**: Fixed in v2\n";
    let nested = block.replace("> - **Bob**", ">   - **Bob**");
    assert!(md.contains(&nested), "{md}");

    let back = import(&md)?;
    let id = back.slides()[2].slide_id;
    assert_eq!(back.slides()[2].title.as_deref(), Some("Review"));
    let notes = back.notes(id)?.unwrap().body.paragraphs;
    assert_eq!(notes.iter().map(text).collect::<Vec<_>>(), ["Speak slowly"]);
    assert_eq!(bodies(&back, id)?[1].paragraphs.len(), 1);
    Ok(())
}

#[test]
fn sections_and_hidden_slides_round_trip() -> Result<()> {
    let deck =
        import("## Slide 1: Intro\n- a\n---\n## Slide 2: Draft\n- b\n---\n## Slide 3: Outro\n- c")?;
    let ids: Vec<_> = deck.slides().iter().map(|s| s.slide_id).collect();
    let section = |n: u32, name: &str, slide_ids: &[u32]| {
        PptxEdit::UpsertSection(SectionInfo {
            id: format!("{{6A0F3E1C-0000-4000-8000-00000000000{n}}}"),
            name: name.into(),
            slide_ids: slide_ids.to_vec(),
        })
    };
    let deck = apply(
        &deck,
        &[
            section(1, "Opening", &ids[..3]),
            section(2, "Closing", &ids[3..]),
            PptxEdit::SetSlideHidden {
                slide_id: ids[2],
                hidden: true,
            },
        ],
    )?;
    let md = markdown(&deck)?;
    assert_eq!(md.matches("# Section:").count(), 2, "{md}");
    assert!(
        md.starts_with("---\n\n# Section: Opening\n\n## Slide 1:"),
        "{md}"
    );
    assert!(md.contains("\n## Slide 3: Draft *(hidden)*\n"), "{md}");
    assert!(
        md.contains("---\n\n# Section: Closing\n\n## Slide 4: Outro\n"),
        "{md}"
    );

    let shown = export_markdown(
        &deck,
        None,
        &ExportOptions {
            skip_hidden: true,
            ..Default::default()
        },
    )?;
    assert_eq!(shown.slides, 3);
    assert!(!shown.markdown.contains("Draft") && shown.markdown.contains("Outro"));

    let back = import(&md)?;
    let titles: Vec<_> = back.slides()[1..]
        .iter()
        .map(|s| (s.title.clone().unwrap_or_default(), s.hidden))
        .collect();
    assert_eq!(
        titles,
        [
            (String::new(), false),
            ("Intro".into(), false),
            ("Draft".into(), true),
            ("Outro".into(), false)
        ]
    );
    Ok(())
}

#[test]
fn import_keeps_image_alt_text_strike_and_builtin_links() -> Result<()> {
    let deck = import(
        "## Slide 1: Pictures\n- ![diagram](https://example.com/a.png)\n\
         See ![](x) and ![a \\] *b*](y) here\n\
         ~~gone~~ and ***both*** [next](ppaction://hlinkshowjump?jump=nextslide)",
    )?;
    let paras = &bodies(&deck, deck.slides()[1].slide_id)?[1].paragraphs;
    assert_eq!(text(&paras[0]), "diagram");
    assert_eq!(text(&paras[1]), "See  and a ] b here");
    for p in &paras[..2] {
        assert!(p.runs.iter().all(|r| r.hyperlink.is_none()));
    }
    let runs = &paras[2].runs;
    assert_eq!(text(&paras[2]), "gone and both next");
    assert_eq!(runs[0].style.strike.as_deref(), Some("sngStrike"));
    assert_eq!(
        (runs[2].style.bold, runs[2].style.italic),
        (Some(true), Some(true))
    );
    assert_eq!(
        runs[4].hyperlink,
        Some(HyperlinkAction::Builtin(
            "ppaction://hlinkshowjump?jump=nextslide".into()
        ))
    );
    Ok(())
}
