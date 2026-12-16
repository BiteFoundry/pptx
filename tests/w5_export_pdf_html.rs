//! Stage 2C exports: tagged PDF with document properties, section bookmarks,
//! built-in jumps, paper layouts and paginated notes, and SVG slides and HTML
//! decks replayed from the same display list.
use anyhow::Result;
use bitefoundry_pptx::{xml_util::REL_HYPERLINK, *};
use cosmic_text::FontSystem;
use pptx_cli::{
    export::*,
    render::{font_is_pdf_embeddable, SceneOp, SlideScene},
};
use std::{collections::HashSet, fs, io::Cursor, path::Path};

const PRESENTATION: &str = "ppt/presentation.xml";
const REL_FONT: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/font";

fn apply(deck: &PptxDeck, edits: &[PptxEdit]) -> Result<PptxDeck> {
    let (patch, _) = deck.apply_edits(edits, &Default::default())?;
    Ok(PptxDeck::from_bytes(
        deck.save_patched_to_bytes(&patch)?,
        Default::default(),
    )?)
}

/// A deck from a Markdown script, one slide per `---` section.
fn deck_of(script: &str) -> Result<PptxDeck> {
    let base = PptxDeck::blank()?;
    apply(&base, &import_markdown_edits(&base, script)?)
}

/// Add `shapes` to slide `index`, and those `extra` returns after it edits other parts.
fn patch(
    deck: &PptxDeck,
    index: usize,
    shapes: &str,
    extra: impl FnOnce(&mut WorkingParts<'_>, &str) -> String,
) -> Result<PptxDeck> {
    let part = deck.slides()[index]
        .part_path
        .trim_start_matches('/')
        .to_owned();
    let mut parts = WorkingParts::new(deck.package());
    let more = extra(&mut parts, &part);
    let xml = parts
        .read_utf8(&part)?
        .replace("</p:spTree>", &format!("{shapes}{more}</p:spTree>"));
    parts.stage(&part, xml);
    let patch = parts.into_patch_and_replay(false)?.0;
    let bytes = deck.package().save_patched_to_bytes(&patch)?;
    Ok(PptxDeck::from_bytes(bytes, Default::default())?)
}

/// A 144 x 72 pt rectangle at (`x`, `y`) pt with `sp_pr` after its geometry.
fn shape(id: u32, [x, y]: [i64; 2], sp_pr: &str, paragraphs: &str) -> String {
    let text = if paragraphs.is_empty() {
        String::new()
    } else {
        format!("<p:txBody><a:bodyPr/><a:lstStyle/>{paragraphs}</p:txBody>")
    };
    format!(
        r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="Shape {id}"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="{}" y="{}"/><a:ext cx="1828800" cy="914400"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom>{sp_pr}</p:spPr>{text}</p:sp>"#,
        x * 12700,
        y * 12700
    )
}

fn para(rpr: &str, text: &str) -> String {
    format!(r#"<a:p><a:r><a:rPr lang="en-US"{rpr}</a:rPr><a:t>{text}</a:t></a:r></a:p>"#)
}

/// A paragraph that runs `ppaction://hlinkshowjump?jump={jump}`.
fn jump(jump: &str) -> String {
    para(
        &format!(r#"><a:hlinkClick r:id="" action="ppaction://hlinkshowjump?jump={jump}"/>"#),
        jump,
    )
}

fn frame(x: i64, y: i64) -> Transform2D {
    Transform2D {
        off_x: x * 12700,
        off_y: y * 12700,
        ext_cx: 160 * 12700,
        ext_cy: 100 * 12700,
        ..Default::default()
    }
}

fn png([r, g, b]: [u8; 3]) -> Result<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    image::RgbImage::from_pixel(12, 8, image::Rgb([r, g, b]))
        .write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}

fn picture(slide_id: u32, bytes: Vec<u8>, xfrm: Transform2D, alt: Option<&str>) -> PptxEdit {
    PptxEdit::AddPicture {
        slide_id,
        bytes,
        xfrm,
        alt_desc: alt.map(Into::into),
        svg_bytes: None,
        alt_title: None,
        crop: None,
        effects: Default::default(),
    }
}

/// Export a PDF and check its byte and page counts against the file.
fn to_pdf(deck: &PptxDeck, options: ExportOptions) -> Result<(PdfExportResult, String)> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("out.pdf");
    let result = export_pdf(deck, &path, &options)?;
    let bytes = fs::read(&path)?;
    assert!(bytes.starts_with(b"%PDF-"));
    assert_eq!(bytes.len(), result.bytes);
    let text = String::from_utf8_lossy(&bytes).into_owned();
    assert_eq!(text.matches("/Type/Page/").count(), result.pages);
    Ok((result, text))
}

/// The number and source of the object that holds `needle`.
fn object<'a>(pdf: &'a str, needle: &str) -> (u32, &'a str) {
    let at = pdf
        .find(needle)
        .unwrap_or_else(|| panic!("{needle} missing"));
    let head = pdf[..at].rfind(" 0 obj").unwrap();
    let line = pdf[..head].rfind('\n').map_or(0, |i| i + 1);
    let end = at + pdf[at..].find("endobj").unwrap();
    (pdf[line..head].trim().parse().unwrap(), &pdf[head..end])
}

/// The object number of the first reference after `key`.
fn reference(source: &str, key: &str) -> u32 {
    let at = source.find(key).unwrap_or_else(|| panic!("{key} missing")) + key.len();
    let digits: String = source[at..]
        .trim_start_matches(|c: char| c.is_whitespace() || c == '[')
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().unwrap()
}

/// The page a `/Dest` in `source` lands on, written inline or as an array object.
fn dest_page(pdf: &str, source: &str) -> u32 {
    let at = source.find("/Dest").expect("/Dest missing") + "/Dest".len();
    let id = reference(source, "/Dest");
    if source[at..].trim_start().starts_with('[') {
        return id;
    }
    let head = format!("\n{id} 0 obj");
    let at = pdf.find(&head).unwrap_or_else(|| panic!("{head} missing")) + head.len();
    reference(&pdf[at..], "")
}

/// Page object numbers in document order.
fn page_refs(pdf: &str) -> Vec<u32> {
    let kids = &pdf[pdf.find("/Kids[").unwrap() + 6..];
    let kids = &kids[..kids.find(']').unwrap()];
    let tokens: Vec<_> = kids.split_whitespace().collect();
    tokens.chunks(3).map(|t| t[0].parse().unwrap()).collect()
}

#[test]
fn core_properties_become_pdf_metadata_without_third_party_names() -> Result<()> {
    let base = deck_of("# Plan\n---\n## Next")?;
    let deck = apply(
        &base,
        &[PptxEdit::SetCoreProperties(CoreProperties {
            title: Some("Roadmap 2027".into()),
            creator: Some("Kim Lee".into()),
            subject: Some("Quarterly goals".into()),
            keywords: Some("plan; goals".into()),
            created: Some("2026-03-04T05:06:07Z".into()),
            ..Default::default()
        })],
    )?;
    let (_, pdf) = to_pdf(&deck, Default::default())?;
    for expected in [
        "Roadmap 2027",
        "Kim Lee",
        "Quarterly goals",
        "goals",
        "2026-03-04",
        concat!("pptx v", env!("CARGO_PKG_VERSION")),
    ] {
        assert!(pdf.contains(expected), "{expected} missing");
    }
    // No third-party name as creator or producer; the PDF 2.0 structure tree still declares
    // the PDF library's namespace for its custom roles, which is not document metadata.
    let namespace = "/NS(https://github.com/LaurenzV/krilla)";
    assert!(!pdf.replace(namespace, "").to_lowercase().contains("krilla"));
    // Without document properties the export still names its producer.
    let (_, plain) = to_pdf(&PptxDeck::blank()?, Default::default())?;
    assert!(plain.contains("pptx v"));
    Ok(())
}

#[test]
fn tagged_pdf_carries_headings_and_picture_alt_text() -> Result<()> {
    let base = deck_of("# Gallery\n---\n## Notes page")?;
    let id = base.slides()[0].slide_id;
    let deck = apply(
        &base,
        &[
            picture(
                id,
                png([30, 120, 190])?,
                frame(40, 200),
                Some("Blue square diagram"),
            ),
            picture(id, png([200, 60, 30])?, frame(240, 200), None),
        ],
    )?;
    let (_, pdf) = to_pdf(&deck, Default::default())?;
    assert!(pdf.contains("/StructTreeRoot") && pdf.contains("/MarkInfo"));
    let (_, figure) = object(&pdf, "Blue square diagram");
    assert!(figure.contains("/Figure"), "{figure}");
    assert!(pdf.contains("/H1"));
    assert!(pdf.contains("/P"));
    // Slides without shapes, and pictures without alt text, still finish.
    to_pdf(&PptxDeck::blank()?, Default::default())?;
    Ok(())
}

#[test]
fn bookmarks_nest_slides_under_their_sections() -> Result<()> {
    let base = deck_of("# One\n---\n## Two\n---\n## Three\n---\n## Four")?;
    let ids: Vec<_> = base.slides().iter().map(|s| s.slide_id).collect();
    let section = |n: u8, name: &str, slides: &[u32]| {
        PptxEdit::UpsertSection(SectionInfo {
            id: format!("{{0000000{n}-1111-2222-3333-444444444444}}"),
            name: name.into(),
            slide_ids: slides.to_vec(),
        })
    };
    let deck = apply(
        &base,
        &[
            section(1, "Intro", &ids[..2]),
            section(2, "Empty", &[]),
            section(3, "Close", &ids[2..3]),
        ],
    )?;
    assert_eq!(deck.sections().len(), 3);
    let (_, pdf) = to_pdf(&deck, Default::default())?;
    let (intro, item) = object(&pdf, "/Title(Intro)");
    assert!(item.contains("/First"), "{item}");
    let (close, _) = object(&pdf, "/Title(Close)");
    assert!(!pdf.contains("(Empty)"));
    let root = reference(&pdf, "/Outlines ");
    // `deck_of` keeps the blank deck's untitled first slide.
    for (title, parent) in [
        ("Slide 1", intro),
        ("Two", intro),
        ("Three", close),
        ("Four", root),
    ] {
        let (_, item) = object(&pdf, &format!("/Title({title})"));
        assert_eq!(reference(item, "/Parent"), parent, "{title}");
    }
    // A section with no exported slide has no bookmark.
    let (_, subset) = to_pdf(
        &deck,
        ExportOptions {
            slide_ids: Some(ids[..2].to_vec()),
            ..Default::default()
        },
    )?;
    assert!(subset.contains("/Title(Intro)") && !subset.contains("(Close)"));
    Ok(())
}

#[test]
fn builtin_show_jumps_become_page_links() -> Result<()> {
    let base = deck_of("# First\n---\n## Middle\n---\n## Last")?;
    let jumps: String = [
        "NextSlide",
        "previousslide",
        "firstslide",
        "lastslide",
        "endshow",
    ]
    .iter()
    .enumerate()
    .map(|(k, j)| shape(100 + k as u32, [40, 60 + 70 * k as i64], "", &jump(j)))
    .collect();
    let deck = patch(&base, 1, &jumps, |_, _| String::new())?;
    let deck = patch(
        &deck,
        2,
        &shape(100, [40, 60], "", &jump("nextslide")),
        |_, _| String::new(),
    )?;
    let (result, pdf) = to_pdf(&deck, Default::default())?;
    assert_eq!(result.pages, 3);
    // Five jumps from the middle slide; the last slide has no next one.
    assert_eq!(pdf.matches("/Subtype/Link").count(), 5);
    let pages = page_refs(&pdf);
    let mut targets: Vec<_> = pdf
        .match_indices("/Subtype/Link")
        .map(|(at, _)| {
            let end = at + pdf[at..].find("endobj").unwrap();
            let start = pdf[..at].rfind(" 0 obj").unwrap();
            let page = dest_page(&pdf, &pdf[start..end]);
            pages.iter().position(|p| *p == page).unwrap()
        })
        .collect();
    targets.sort();
    assert_eq!(targets, [0, 0, 2, 2, 2]);
    // Alone, the middle slide jumps to itself for first, last and end.
    let only = ExportOptions {
        slide_ids: Some(vec![deck.slides()[1].slide_id]),
        ..Default::default()
    };
    let (_, pdf) = to_pdf(&deck, only)?;
    assert_eq!(pdf.matches("/Subtype/Link").count(), 3);
    Ok(())
}

#[test]
fn paper_size_orientation_and_three_slide_handouts() -> Result<()> {
    let deck = deck_of("# A\n---\n## B\n---\n## C\n---\n## D")?;
    let cases = [
        (
            PdfLayout::Handout3,
            PaperSize::A4,
            true,
            2,
            "[0 0 841.89 595.28]",
        ),
        (
            PdfLayout::Handout3,
            PaperSize::Letter,
            false,
            2,
            "[0 0 612 792]",
        ),
        (
            PdfLayout::Handout2,
            PaperSize::Letter,
            true,
            2,
            "[0 0 792 612]",
        ),
        (
            PdfLayout::Notes,
            PaperSize::A4,
            false,
            4,
            "[0 0 595.28 841.89]",
        ),
        (
            PdfLayout::Handout6,
            PaperSize::A4,
            true,
            1,
            "[0 0 841.89 595.28]",
        ),
    ];
    for (layout, paper_size, landscape, pages, media_box) in cases {
        let (result, pdf) = to_pdf(
            &deck,
            ExportOptions {
                layout,
                paper_size,
                landscape,
                ..Default::default()
            },
        )?;
        assert_eq!(result.pages, pages, "{layout:?}");
        let media_box = format!("/MediaBox{media_box}");
        assert_eq!(
            pdf.matches(&media_box).count(),
            pages,
            "{layout:?} {media_box}"
        );
    }
    // The slide deck itself keeps the slide size whatever the paper.
    let (_, pdf) = to_pdf(
        &deck,
        ExportOptions {
            paper_size: PaperSize::A4,
            landscape: true,
            ..Default::default()
        },
    )?;
    assert_eq!(pdf.matches("/MediaBox[0 0 960 540]").count(), 4);
    Ok(())
}

fn run(text: String, bold: bool, italic: bool) -> TextRun {
    TextRun {
        text,
        style: TextStyle {
            bold: Some(bold),
            italic: Some(italic),
            ..Default::default()
        },
        hyperlink: None,
        line_break: false,
        field_type: None,
        field: None,
        equation: None,
        xml_span: None,
    }
}

#[test]
fn long_rich_notes_continue_on_more_pages_and_jumps_follow() -> Result<()> {
    let base = deck_of("# Deck\n---\n## Long notes\n---\n## After")?;
    let [first, after] = [1, 2].map(|i| base.slides()[i].slide_id);
    let paragraphs = (0..90)
        .map(|k| TextParagraph {
            level: (k % 3) as u8,
            style: TextStyle {
                bullet: (k % 2 == 0).then(|| BulletSpec::Char('•'.into())),
                ..Default::default()
            },
            runs: vec![
                run(format!("Point {k}: "), true, false),
                run(
                    "detail that wraps across the notes column ".repeat(3),
                    false,
                    k % 4 == 1,
                ),
            ],
            ..Default::default()
        })
        .collect();
    let notes = TextBody {
        props: Default::default(),
        paragraphs,
        xml_span: None,
    };
    let body = base
        .shapes(first)?
        .into_iter()
        .find(|s| matches!(&s.kind, ShapeKind::Shape { text: Some(t), .. } if !t.paragraphs.is_empty()))
        .map(|s| s.id)
        .unwrap();
    let deck = apply(
        &base,
        &[
            PptxEdit::SetNotes {
                slide_id: first,
                body: notes,
            },
            PptxEdit::SetHyperlink {
                slide_id: first,
                shape_id: body,
                paragraph: 0,
                run: 0,
                action: Some(HyperlinkAction::SlideJump {
                    rel_id: String::new(),
                    target_slide_id: after,
                }),
            },
        ],
    )?;
    let (result, pdf) = to_pdf(
        &deck,
        ExportOptions {
            layout: PdfLayout::Notes,
            ..Default::default()
        },
    )?;
    // One page each for the blank and closing slides, two or more for the notes.
    assert!(result.pages >= 4, "{}", result.pages);
    let pages = page_refs(&pdf);
    assert_eq!(pages.len(), result.pages);
    // The jump on the first slide, and the second bookmark, land on the last page.
    let (_, link) = object(&pdf, "/Subtype/Link");
    assert_eq!(dest_page(&pdf, link), *pages.last().unwrap());
    let (_, bookmark) = object(&pdf, "/Title(After)");
    assert_eq!(dest_page(&pdf, bookmark), *pages.last().unwrap());
    Ok(())
}

/// `(x, value)` of attribute `name` in the first element after `at`.
fn attr(svg: &str, at: usize, element: &str, name: &str) -> f32 {
    let start = at + svg[at..].find(element).unwrap();
    let tag = &svg[start..start + svg[start..].find('>').unwrap()];
    let key = format!(" {name}=\"");
    let value = &tag[tag.find(&key).unwrap() + key.len()..];
    value[..value.find('"').unwrap()].parse().unwrap()
}

#[test]
fn right_to_left_underline_spans_the_whole_run() -> Result<()> {
    let text = "שלום עולם טוב";
    let rtl = format!(
        r#"<a:p><a:pPr algn="r" rtl="1"/><a:r><a:rPr lang="he-IL" u="sng" strike="sngStrike"/><a:t>{text}</a:t></a:r></a:p>"#
    );
    let deck = patch(
        &PptxDeck::blank()?,
        0,
        &shape(100, [60, 60], "", &rtl),
        |_, _| String::new(),
    )?;
    let id = deck.slides()[0].slide_id;
    let scene = SlideScene::build(&deck, id, &mut FontSystem::new())?;
    let run = scene
        .ops
        .iter()
        .flat_map(|op| match op {
            SceneOp::DrawText { runs, .. } => runs.as_slice(),
            _ => &[],
        })
        .find(|r| r.underline && r.glyphs.len() > 1)
        .expect("underlined run");
    let left = run.glyphs.iter().map(|g| g.x).fold(f32::INFINITY, f32::min);
    assert!(run.glyphs[0].x > left, "glyphs start at the right edge");
    to_pdf(&deck, Default::default())?;
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("rtl.svg");
    export_svg_slides(&deck, &file, &Default::default())?;
    let svg = fs::read_to_string(&file)?;
    let at = svg.find(text).unwrap();
    let start = svg[..at].rfind("<text").unwrap();
    let (x, width) = (
        attr(&svg, start, "<text", "x"),
        attr(&svg, start, "<text", "textLength"),
    );
    for line in 0..2 {
        let rect = at + svg[at..].match_indices("<rect").nth(line).unwrap().0 - at;
        assert!((attr(&svg, rect, "<rect", "x") - x).abs() < 0.01);
        assert!((attr(&svg, rect, "<rect", "width") - width).abs() < 0.01);
    }
    assert!(width > run.glyphs[0].w * 2.);
    Ok(())
}

/// A baseline CMYK JPEG, 8 x 8 pixels, with an Adobe marker: every block is flat.
fn cmyk_jpeg() -> Vec<u8> {
    let mut j = vec![0xff, 0xd8];
    j.extend([
        0xff, 0xee, 0, 14, b'A', b'd', b'o', b'b', b'e', 0, 100, 0, 0, 0, 0, 0,
    ]);
    j.extend([0xff, 0xdb, 0, 67, 0]);
    j.extend([1u8; 64]);
    j.extend([0xff, 0xc0, 0, 20, 8, 0, 8, 0, 8, 4]);
    for id in 1..=4 {
        j.extend([id, 0x11, 0]);
    }
    // One 1-bit code each: DC difference 0 and end of block.
    for class in [0x00, 0x10] {
        j.extend([0xff, 0xc4, 0, 20, class, 1]);
        j.extend([0u8; 16]);
    }
    j.extend([0xff, 0xda, 0, 14, 4]);
    for id in 1..=4 {
        j.extend([id, 0x00]);
    }
    j.extend([0, 63, 0, 0x00, 0xff, 0xd9]);
    j
}

#[test]
fn cmyk_jpeg_is_embedded_as_decoded_pixels() -> Result<()> {
    let jpeg = cmyk_jpeg();
    let decoded = image::load_from_memory(&jpeg)?;
    assert_eq!((decoded.width(), decoded.height()), (8, 8));
    let base = PptxDeck::blank()?;
    let id = base.slides()[0].slide_id;
    let deck = apply(&base, &[picture(id, jpeg, frame(60, 60), Some("CMYK"))])?;
    let (_, pdf) = to_pdf(&deck, Default::default())?;
    assert!(pdf.contains("/Subtype/Image"));
    assert!(!pdf.contains("/DCTDecode") && !pdf.contains("/DeviceCMYK"));
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("cmyk.svg");
    export_svg_slides(&deck, &file, &Default::default())?;
    let svg = fs::read_to_string(file)?;
    assert!(svg.contains("data:image/png;base64,") && !svg.contains("data:image/jpeg"));
    Ok(())
}

fn names(files: &[std::path::PathBuf]) -> Vec<String> {
    files
        .iter()
        .map(|f| f.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn hidden_slides_are_skipped_and_files_keep_deck_numbers() -> Result<()> {
    let base = deck_of("# One\n---\n## Two\n---\n## Three")?;
    let hidden = base.slides()[1].slide_id;
    let deck = apply(
        &base,
        &[PptxEdit::SetSlideHidden {
            slide_id: hidden,
            hidden: true,
        }],
    )?;
    let options = ExportOptions {
        skip_hidden: true,
        dpi: 12,
        ..Default::default()
    };
    let (result, _) = to_pdf(&deck, options.clone())?;
    assert_eq!(result.pages, 2);
    let dir = tempfile::tempdir()?;
    let pngs = export_pngs(&deck, &dir.path().join("png"), &options)?;
    assert_eq!(names(&pngs.files), ["slide-001.png", "slide-003.png"]);
    let svgs = export_svg_slides(&deck, &dir.path().join("svg"), &options)?;
    assert_eq!(names(&svgs.files), ["slide-001.svg", "slide-003.svg"]);
    assert!(svgs.files.iter().all(|f| f.exists()));
    let html_path = dir.path().join("deck.html");
    let html = export_html_deck(&deck, &html_path, &options)?;
    assert_eq!(html.slides, 2);
    let html = fs::read_to_string(html_path)?;
    assert!(html.contains(r#"id="slide-1""#) && html.contains(r#"id="slide-3""#));
    assert!(!html.contains(r#"id="slide-2""#));
    // Hidden slides stay in by default.
    let all = export_svg_slides(&deck, &dir.path().join("all"), &Default::default())?;
    assert_eq!(all.files.len(), 3);
    Ok(())
}

/// A deck exercising every display list op, links of each kind, and markup in its text.
fn markup_deck() -> Result<PptxDeck> {
    let base = deck_of("# Cover\n---\n## Target")?;
    let id = base.slides()[0].slide_id;
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><script>alert(1)</script><rect id="a" width="10" height="10" fill="#c00"/></svg>"##;
    let deck = apply(
        &base,
        &[
            PptxEdit::SetCoreProperties(CoreProperties {
                title: Some(r#"Deck <script>alert("x")</script> & co"#.into()),
                ..Default::default()
            }),
            PptxEdit::AddPicture {
                slide_id: id,
                bytes: png([200, 0, 0])?,
                xfrm: frame(520, 40),
                alt_desc: Some(r#"Logo "red" <svg>"#.into()),
                svg_bytes: Some(svg.to_vec()),
                alt_title: None,
                crop: None,
                effects: Default::default(),
            },
            picture(id, png([20, 120, 60])?, frame(520, 300), None),
            PptxEdit::SetNotes {
                slide_id: id,
                body: TextBody {
                    props: Default::default(),
                    paragraphs: vec![TextParagraph {
                        runs: vec![run("<script>alert(2)</script> & notes".into(), true, false)],
                        ..Default::default()
                    }],
                    xml_span: None,
                },
            },
        ],
    )?;
    let pattern = r#"<a:pattFill prst="dkDnDiag"><a:fgClr><a:srgbClr val="1F4E79"/></a:fgClr><a:bgClr><a:srgbClr val="FFFFFF"/></a:bgClr></a:pattFill>"#;
    let shadow = r#"<a:solidFill><a:srgbClr val="C00000"/></a:solidFill><a:effectLst><a:outerShdw blurRad="50800" dist="38100" dir="2700000"><a:srgbClr val="000000"><a:alpha val="40000"/></a:srgbClr></a:outerShdw></a:effectLst>"#;
    let soft = r#"<a:solidFill><a:srgbClr val="2E75B6"/></a:solidFill><a:effectLst><a:softEdge rad="63500"/></a:effectLst>"#;
    let gradient = r#"<a:gradFill><a:gsLst><a:gs pos="0"><a:srgbClr val="FF0000"/></a:gs><a:gs pos="100000"><a:srgbClr val="0000FF"/></a:gs></a:gsLst><a:lin ang="0"/></a:gradFill><a:ln w="38100"><a:solidFill><a:srgbClr val="00B050"/></a:solidFill><a:prstDash val="dash"/></a:ln>"#;
    let markup = para(
        r#" sz="1000">"#,
        r#"&lt;script&gt;x&amp;"y"&lt;/script&gt;"#,
    );
    let shapes = [
        shape(100, [40, 40], pattern, ""),
        shape(101, [220, 40], shadow, ""),
        shape(102, [40, 160], soft, ""),
        shape(103, [220, 160], gradient, &markup),
    ]
    .concat();
    patch(&deck, 0, &shapes, |parts, part| {
        let mut links = String::new();
        for (k, url) in [
            "javascript:alert(1)",
            "https://example.org/?a=1&b=2",
            "file:///etc/passwd",
        ]
        .into_iter()
        .enumerate()
        {
            let rid = parts.ensure_rel(part, REL_HYPERLINK, url, true).unwrap();
            let link = para(&format!(r#"><a:hlinkClick r:id="{rid}"/>"#), "link");
            links += &shape(110 + k as u32, [40 + 160 * k as i64, 300], "", &link);
        }
        links + &shape(120, [40, 400], "", &jump("nextslide"))
    })
    .and_then(|deck| {
        // The second slide has gradient defs of its own, which must not clash with the first's.
        patch(&deck, 1, &shape(130, [40, 160], gradient, ""), |_, _| {
            String::new()
        })
    })
}

/// Every `id` attribute value in order.
fn ids(markup: &str) -> Vec<&str> {
    markup
        .match_indices(" id=\"")
        .map(|(at, m)| {
            let rest = &markup[at + m.len()..];
            &rest[..rest.find('"').unwrap()]
        })
        .collect()
}

fn hrefs(markup: &str) -> Vec<&str> {
    markup
        .match_indices(" href=\"")
        .map(|(at, m)| {
            let rest = &markup[at + m.len()..];
            &rest[..rest.find('"').unwrap()]
        })
        .collect()
}

fn parse_svg(svg: &str) {
    let svg = if svg.contains("xmlns=") {
        svg.to_owned()
    } else {
        svg.replacen("<svg ", r#"<svg xmlns="http://www.w3.org/2000/svg" "#, 1)
    };
    if let Err(e) = resvg::usvg::Tree::from_data(svg.as_bytes(), &Default::default()) {
        panic!("invalid SVG ({e}): {svg}");
    }
}

#[test]
fn svg_and_html_are_self_contained_escaped_and_cover_every_op() -> Result<()> {
    let deck = markup_deck()?;
    let id = deck.slides()[0].slide_id;
    let scene = SlideScene::build(&deck, id, &mut FontSystem::new())?;
    let has = |f: fn(&SceneOp) -> bool| scene.ops.iter().any(f);
    assert!(has(|op| matches!(op, SceneOp::DrawSvg { .. })));
    assert!(has(|op| matches!(op, SceneOp::PatternFill { .. })));
    assert!(has(|op| matches!(op, SceneOp::EffectLayer { .. })));
    assert!(has(|op| matches!(op, SceneOp::FilteredGroup { .. })));
    assert!(has(|op| matches!(op, SceneOp::DrawImage { .. })));
    assert!(has(|op| matches!(op, SceneOp::StrokePath { .. })));
    assert_eq!(scene.links.len(), 4);

    let dir = tempfile::tempdir()?;
    let out = dir.path().join("svg");
    let result = export_svg_slides(&deck, &out, &Default::default())?;
    assert_eq!(names(&result.files), ["slide-001.svg", "slide-002.svg"]);
    let svg = fs::read_to_string(&result.files[0])?;
    parse_svg(&svg);
    assert!(svg.starts_with("<?xml") && svg.contains(r#"width="960pt" height="540pt""#));
    for expected in [
        "data:image/svg+xml;base64,",
        "<pattern",
        "data:image/png;base64,",
        "<linearGradient",
        "stroke-dasharray",
        "&lt;script&gt;x&amp;&quot;y&quot;&lt;/",
        "Logo &quot;red&quot; &lt;svg&gt;",
        r#"href="https://example.org/?a=1&amp;b=2""#,
        r#"href="slide-002.svg""#,
    ] {
        assert!(svg.contains(expected), "{expected} missing from SVG");
    }
    assert!(!svg.contains("<script") && !svg.to_lowercase().contains("javascript:"));
    assert!(!svg.contains("file:"));
    let mut seen = HashSet::new();
    assert!(ids(&svg).into_iter().all(|id| seen.insert(id)));
    assert!(export_svg_slides(&deck, &out, &Default::default()).is_err());
    assert_eq!(svg, fs::read_to_string(&result.files[0])?);

    let html_path = dir.path().join("deck.html");
    let result = export_html_deck(&deck, &html_path, &Default::default())?;
    let html = fs::read_to_string(&html_path)?;
    assert_eq!((result.slides, result.bytes), (2, html.len()));
    assert!(html.starts_with("<!doctype html>"));
    assert!(html.contains(
        "<title>Deck &lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt; &amp; co</title>"
    ));
    assert!(html.contains("&lt;script&gt;alert(2)&lt;/script&gt; &amp; notes"));
    assert_eq!(html.matches("<script").count(), 1);
    for external in [
        "<link",
        " src=",
        "@import",
        "url(http",
        "javascript:",
        "file:",
    ] {
        assert!(!html.to_lowercase().contains(external), "{external}");
    }
    for href in hrefs(&html) {
        assert!(
            href.starts_with("#slide-")
                || href.starts_with("data:")
                || href.starts_with("https://example.org/"),
            "{href}"
        );
    }
    assert!(html.contains(r##"href="#slide-2""##));
    let mut seen = HashSet::new();
    let all = ids(&html);
    assert!(all.iter().all(|id| seen.insert(*id)), "{all:?}");
    assert!(
        all.iter().any(|id| id.starts_with("s1_")) && all.iter().any(|id| id.starts_with("s2_"))
    );
    for (at, _) in html.match_indices("<svg ") {
        let end = at + html[at..].find("</svg>").unwrap() + 6;
        parse_svg(&html[at..end]);
    }
    assert!(export_html_deck(&deck, &html_path, &Default::default()).is_err());
    assert_eq!(html, fs::read_to_string(&html_path)?);
    let empty = ExportOptions {
        slide_ids: Some(vec![]),
        ..Default::default()
    };
    assert!(export_html_deck(&deck, &dir.path().join("none.html"), &empty).is_err());
    assert!(export_svg_slides(&deck, &dir.path().join("none"), &empty).is_err());
    Ok(())
}

/// An installed font that may be embedded, copied under a new family name of the same
/// length, with its OS/2 embedding permissions set to `fs_type`.
fn renamed_font(fs_type: u16) -> Option<(String, Vec<u8>)> {
    let fonts = FontSystem::new();
    let db = fonts.db();
    let preferred = [
        "Arial",
        "Segoe UI",
        "DejaVu Sans",
        "Liberation Sans",
        "Helvetica",
    ];
    let mut faces: Vec<_> = db
        .faces()
        .filter(|f| {
            f.index == 0
                && f.weight == cosmic_text::Weight::NORMAL
                && f.style == cosmic_text::Style::Normal
                && f.stretch == cosmic_text::Stretch::Normal
        })
        .filter_map(|f| Some((f, f.families.first()?.0.clone())))
        .filter(|(_, name)| {
            name.len() >= 5 && name.chars().all(|c| c.is_ascii_alphabetic() || c == ' ')
        })
        .collect();
    faces.sort_by_key(|(_, name)| preferred.iter().position(|p| p == name).unwrap_or(99));
    for (face, family) in faces {
        let Some(mut font) = db
            .with_face_data(face.id, |bytes, _| {
                let sfnt = bytes.starts_with(&[0, 1, 0, 0]) || bytes.starts_with(b"OTTO");
                (sfnt && font_is_pdf_embeddable(bytes, 0)).then(|| bytes.to_vec())
            })
            .flatten()
        else {
            continue;
        };
        let table = |font: &[u8], tag: &[u8; 4]| {
            let count = u16::from_be_bytes([font[4], font[5]]) as usize;
            (0..count)
                .map(|i| 12 + 16 * i)
                .find(|&r| &font[r..r + 4] == tag)
                .map(|r| {
                    let at = u32::from_be_bytes(font[r + 8..r + 12].try_into().unwrap()) as usize;
                    let len = u32::from_be_bytes(font[r + 12..r + 16].try_into().unwrap()) as usize;
                    at..at + len
                })
        };
        let (Some(os2), Some(name)) = (table(&font, b"OS/2"), table(&font, b"name")) else {
            continue;
        };
        font[os2.start + 8..os2.start + 10].copy_from_slice(&fs_type.to_be_bytes());
        let renamed = format!("Qz{}", "x".repeat(family.len() - 2));
        let compact = family.replace(' ', "");
        let mut spans = vec![];
        for (old, new) in [
            (family.clone(), renamed.clone()),
            (
                compact.clone(),
                format!("Qz{}", "x".repeat(compact.len() - 2)),
            ),
        ] {
            spans.push((old.as_bytes().to_vec(), new.as_bytes().to_vec()));
            let wide = |s: &str| {
                s.encode_utf16()
                    .flat_map(u16::to_be_bytes)
                    .collect::<Vec<_>>()
            };
            spans.push((wide(&old), wide(&new)));
        }
        let names = &mut font[name];
        for (old, new) in spans {
            let mut at = 0;
            while let Some(k) = names[at..].windows(old.len()).position(|w| w == old) {
                names[at + k..at + k + old.len()].copy_from_slice(&new);
                at += k + old.len();
            }
        }
        return Some((renamed, font));
    }
    None
}

fn font_deck(family: &str, font: Vec<u8>) -> Result<PptxDeck> {
    let text = para(
        &format!(r#"><a:latin typeface="{family}"/>"#),
        "Embedded sample text",
    );
    patch(
        &PptxDeck::blank()?,
        0,
        &shape(100, [60, 60], "", &text),
        |parts, _| {
            let path = "ppt/fonts/font1.fntdata";
            parts.stage(path, font);
            parts
                .ensure_ct_override(path, "application/x-font-ttf")
                .unwrap();
            let rid = parts
                .ensure_rel(PRESENTATION, REL_FONT, "fonts/font1.fntdata", false)
                .unwrap();
            let list = format!(
                r#"<p:embeddedFontLst><p:embeddedFont><p:font typeface="{family}"/><p:regular r:id="{rid}"/></p:embeddedFont></p:embeddedFontLst>"#
            );
            let mut xml = parts.read_utf8(PRESENTATION).unwrap();
            let at = xml.find("<p:notesSz").unwrap();
            let end = at + xml[at..].find("/>").unwrap() + 2;
            xml.insert_str(end, &list);
            parts.stage(PRESENTATION, xml);
            String::new()
        },
    )
}

#[test]
fn restricted_deck_fonts_are_drawn_as_outlines_and_reported() -> Result<()> {
    let (Some((family, open)), Some((_, restricted))) = (renamed_font(0), renamed_font(2)) else {
        eprintln!("no installed font that permits embedding; skipped");
        return Ok(());
    };
    let (result, pdf) = to_pdf(&font_deck(&family, open)?, Default::default())?;
    let base_fonts: Vec<_> = pdf
        .match_indices("/BaseFont")
        .map(|(i, _)| &pdf[i..(i + 40).min(pdf.len())])
        .collect();
    assert!(
        pdf.contains("+Qz"),
        "the embeddable deck font ({family}) is embedded; substituted={:?}, base_fonts={base_fonts:?}",
        result.substituted_fonts
    );
    assert!(!result.substituted_fonts.contains(&family));
    let (result, pdf) = to_pdf(&font_deck(&family, restricted)?, Default::default())?;
    assert!(
        !pdf.contains("+Qz"),
        "the restricted deck font is not embedded"
    );
    assert!(
        result.substituted_fonts.contains(&family),
        "{:?}",
        result.substituted_fonts
    );
    Ok(())
}

#[test]
fn single_svg_path_and_overwrite() -> Result<()> {
    let deck = PptxDeck::blank()?;
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("only.svg");
    let first = export_svg_slides(&deck, &file, &Default::default())?;
    assert_eq!(first.files, [file.as_path()]);
    assert!(export_svg_slides(&deck, &file, &Default::default()).is_err());
    let again = ExportOptions {
        overwrite: true,
        ..Default::default()
    };
    export_svg_slides(&deck, &file, &again)?;
    parse_svg(&fs::read_to_string(&file)?);
    assert!(!Path::new(&dir.path().join("slide-001.svg")).exists());
    Ok(())
}
